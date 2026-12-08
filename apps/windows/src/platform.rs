use crate::feedback::Feedback;
use crate::settings::{check_route, Endpoint, Preset};
use h3_audio::{ElasticBuffer, Extractor, Fade, Mode, Output, RATE};
use std::{
    ptr, slice,
    sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};
use windows::{
    core::{Result as WinResult, HSTRING, PWSTR},
    Win32::{
        Devices::FunctionDiscovery::{PKEY_Device_ContainerId, PKEY_Device_FriendlyName},
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::{Audio::*, Multimedia::WAVE_FORMAT_IEEE_FLOAT},
        System::{
            Com::{StructuredStorage::PropVariantToStringAlloc, *},
            Threading::*,
        },
        UI::Shell::PropertiesSystem::PROPERTYKEY,
    },
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub struct Apartment(std::marker::PhantomData<std::rc::Rc<()>>);
impl Apartment {
    pub fn new(model: COINIT) -> WinResult<Self> {
        unsafe { CoInitializeEx(None, model).ok()? };
        Ok(Self(std::marker::PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

unsafe fn owned_text(p: PWSTR) -> WinResult<String> {
    // IMMDevice::GetId and PropVariantToStringAlloc return a COM-task allocation.
    let result = p.to_string();
    CoTaskMemFree(Some(p.0.cast()));
    Ok(result?)
}
fn enumerator() -> WinResult<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}
unsafe fn property(d: &IMMDevice, k: &PROPERTYKEY) -> WinResult<String> {
    let prop = d.OpenPropertyStore(STGM_READ)?.GetValue(k)?;
    owned_text(PropVariantToStringAlloc(&prop)?)
}
unsafe fn endpoint(d: &IMMDevice) -> WinResult<Endpoint> {
    Ok(Endpoint {
        id: owned_text(d.GetId()?)?,
        name: property(d, &PKEY_Device_FriendlyName)?,
        container: property(d, &PKEY_Device_ContainerId)
            .ok()
            .filter(|s| !s.is_empty() && !s.contains("00000000-0000-0000-0000-000000000000")),
    })
}
pub fn endpoints() -> WinResult<Vec<Endpoint>> {
    unsafe {
        let devices = enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        (0..devices.GetCount()?)
            .map(|i| endpoint(&devices.Item(i)?))
            .collect()
    }
}
pub fn defaults() -> WinResult<[String; 3]> {
    unsafe {
        let e = enumerator()?;
        Ok([
            owned_text(e.GetDefaultAudioEndpoint(eRender, eConsole)?.GetId()?)?,
            owned_text(e.GetDefaultAudioEndpoint(eRender, eMultimedia)?.GetId()?)?,
            owned_text(
                e.GetDefaultAudioEndpoint(eRender, eCommunications)?
                    .GetId()?,
            )?,
        ])
    }
}
pub fn active(id: &str) -> bool {
    unsafe {
        enumerator()
            .and_then(|e| e.GetDevice(&HSTRING::from(id)))
            .and_then(|d| d.GetState())
            .is_ok_and(|s| s == DEVICE_STATE_ACTIVE)
    }
}

pub struct Live {
    pub stop: AtomicBool,
    pub mode: AtomicU32,
    pub effect: AtomicU32,
    pub level: AtomicU32,
    pub frames: AtomicU32,
    pub queued: AtomicU32,
    pub target: AtomicU32,
    pub padding: AtomicU32,
    pub ppm: AtomicI32,
    pub dsp_ns: AtomicU64,
    pub underruns: AtomicU64,
    pub overruns: AtomicU64,
    pub gaps: AtomicU64,
}
impl Live {
    pub fn new(p: &Preset) -> Self {
        Self {
            stop: false.into(),
            mode: (p.mode as u32).into(),
            effect: p.effect.into(),
            level: p.level.into(),
            frames: 0.into(),
            queued: 0.into(),
            target: 0.into(),
            padding: 0.into(),
            ppm: 0.into(),
            dsp_ns: 0.into(),
            underruns: 0.into(),
            overruns: 0.into(),
            gaps: 0.into(),
        }
    }
}

/// All COM interfaces and leased buffers stay on this MTA thread.
pub fn play(p: &Preset, l: &Live, expected: &[String; 3]) -> Result<()> {
    let _apt = Apartment::new(COINIT_MULTITHREADED)?;
    let e = enumerator()?;
    let front = unsafe { e.GetDevice(&HSTRING::from(&p.capture))? };
    let back = unsafe { e.GetDevice(&HSTRING::from(&p.output))? };
    let watch = crate::notifications::Watch::register(&e, [&p.capture, &p.output], expected)?;
    let current = defaults()?;
    check_route(
        &unsafe { endpoint(&front)? },
        &unsafe { endpoint(&back)? },
        &current,
    )?;
    if &current != expected {
        return Err("開始中に既定端点が変更されました".into());
    }
    let routes = p.routes()?;
    let mut delays = routes.map(|r| vec![0.; r.delay_frames]);
    let mut speakers = routes.map(Output::new);
    let mut engine = Extractor::new();
    let mut feedback = Feedback::default();
    let mut stop_fade = Fade::default();
    let event = Event(unsafe { CreateEventW(None, false, false, None)? });
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: 2,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: (RATE * 8) as u32,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let common = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe {
        let capture: IAudioClient = front.Activate(CLSCTX_ALL, None)?;
        let render: IAudioClient = back.Activate(CLSCTX_ALL, None)?;
        capture.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            common | AUDCLNT_STREAMFLAGS_LOOPBACK,
            300_000,
            0,
            &format,
            None,
        )?;
        render.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            common | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            300_000,
            0,
            &format,
            None,
        )?;
        render.SetEventHandle(event.0)?;
        let rec: IAudioCaptureClient = capture.GetService()?;
        let out: IAudioRenderClient = render.GetService()?;
        let cap_max = capture.GetBufferSize()? as usize;
        let capacity = render.GetBufferSize()?;
        if cap_max == 0 || cap_max > RATE || capacity == 0 || capacity as usize > RATE {
            return Err("端点のバッファ長が範囲外です".into());
        }
        let mut period = 0;
        render.GetDevicePeriod(Some(&mut period), None)?;
        let period_frames = (period.max(0) as usize * RATE / 10_000_000).clamp(64, RATE / 4);
        let mut target = (period_frames * 3).max(720);
        let max_target = (target * 2).max(capacity as usize + 2);
        let mut storage = vec![[0.; 2]; (max_target * 2).max(cap_max * 2)];
        let mut fifo = ElasticBuffer::new(&mut storage).map_err(|_| "invalid FIFO size")?;
        out.GetBuffer(capacity)?;
        out.ReleaseBuffer(capacity, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        capture.Start()?;
        render.Start()?;
        loop {
            match WaitForSingleObject(event.0, 250) {
                WAIT_OBJECT_0 => (),
                WAIT_TIMEOUT => return Err("後方端点からの通知が途切れました".into()),
                _ => return Err("端点イベントに失敗しました".into()),
            }
            if watch.changed() {
                return Err("端点または既定経路が変わりました。再選択して開始してください".into());
            }
            let stopping = l.stop.load(Relaxed);
            let mode = match l.mode.load(Relaxed) {
                1 => Mode::MidSide,
                2 => Mode::Adaptive,
                _ => Mode::Off,
            };
            let level = l.level.load(Relaxed) as f32 / 100.;
            let amount = l.effect.load(Relaxed) as f32 / 100.;
            // A backlogged capture device cannot starve the render deadline.
            for _ in 0..8 {
                if rec.GetNextPacketSize()? == 0 {
                    break;
                }
                let mut data = ptr::null_mut();
                let mut count = 0;
                let mut flags = 0;
                rec.GetBuffer(&mut data, &mut count, &mut flags, None, None)?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if count as usize > cap_max
                    || (count > 0
                        && !silent
                        && (data.is_null() || !data.cast::<f32>().is_aligned()))
                {
                    rec.ReleaseBuffer(count)?;
                    return Err("取り込みバッファが不正です".into());
                }
                let samples = if silent || count == 0 {
                    &[][..]
                } else {
                    slice::from_raw_parts(data.cast::<[f32; 2]>(), count as usize)
                };
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    fifo.flush();
                    engine = Extractor::new();
                    for s in &mut speakers {
                        s.reset();
                    }
                    l.gaps.fetch_add(1, Relaxed);
                }
                let start = Instant::now();
                let mut fault = None;
                for f in samples
                    .iter()
                    .copied()
                    .chain(std::iter::repeat([0.; 2]))
                    .take(count as usize)
                {
                    if feedback.captured(f) {
                        fault = Some("出力音の再取り込みを検出しました");
                        break;
                    }
                    let scene = engine.frame(f, mode, amount);
                    if !scene.valid {
                        fault = Some("異常な入力サンプルを検出しました");
                        break;
                    }
                    let audio =
                        std::array::from_fn(|c| speakers[c].frame(&scene, level, &mut delays[c]));
                    fifo.push(audio);
                }
                l.dsp_ns.store(start.elapsed().as_nanos() as u64, Relaxed);
                l.frames.store(count, Relaxed);
                rec.ReleaseBuffer(count)?;
                if let Some(reason) = fault {
                    return Err(reason.into());
                }
            }
            let padding = render.GetCurrentPadding()?;
            l.padding.store(padding, Relaxed);
            let available = capacity
                .checked_sub(padding)
                .ok_or("端点のパディングが不正です")?;
            if available == 0 {
                continue;
            }
            l.queued.store(fifo.fill() as u32, Relaxed);
            let previous_underruns = fifo.underruns;
            fifo.prepare(target, available as usize);
            let data = out.GetBuffer(available)?;
            if data.is_null() || !data.cast::<f32>().is_aligned() {
                out.ReleaseBuffer(available, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                return Err("出力バッファが不正です".into());
            }
            let dst = slice::from_raw_parts_mut(
                data.cast::<std::mem::MaybeUninit<[f32; 2]>>(),
                available as usize,
            );
            let mut gain = 1.;
            for v in dst {
                gain = stop_fade.next(if stopping { 0. } else { 1. });
                let frame = fifo.frame().map(|x| h3_audio::limit(x * gain));
                v.write(frame);
                feedback.sent(frame);
            }
            out.ReleaseBuffer(available, 0)?;
            if fifo.underruns != previous_underruns {
                target = (target + period_frames).min(max_target);
            }
            l.target.store(target as u32, Relaxed);
            l.ppm.store(fifo.servo.ppm as i32, Relaxed);
            l.underruns.store(fifo.underruns, Relaxed);
            l.overruns.store(fifo.overruns, Relaxed);
            if stopping && gain == 0. {
                // Let the final faded frames leave the shared-mode stream.
                std::thread::sleep(Duration::from_secs_f64(capacity as f64 / RATE as f64));
                render.Stop()?;
                capture.Stop()?;
                return Ok(());
            }
        }
    }
}
