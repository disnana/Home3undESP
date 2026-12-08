use crate::{
    buffering::Buffering,
    feedback::Feedback,
    render_rate::To44100,
    settings::{check_route, Endpoint, OutputProfile, Preset},
    wasapi,
};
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
        Media::Audio::*,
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
    pub rate: AtomicU32,
    pub period: AtomicU32,
    pub path: AtomicU32,
    pub stream_latency_us: AtomicU32,
    pub host_frames: AtomicU32,
    pub skipped: AtomicU64,
    pub late: AtomicU64,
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
            rate: (RATE as u32).into(),
            period: 0.into(),
            path: 0.into(),
            stream_latency_us: u32::MAX.into(),
            host_frames: 0.into(),
            skipped: 0.into(),
            late: 0.into(),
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
    let bt = p.output_profile == OutputProfile::Bluetooth;
    let capture_event = Event(unsafe { CreateEventW(None, false, false, None)? });
    unsafe {
        let (capture, capture_driven) = wasapi::capture(&front, bt.then_some(capture_event.0))?;
        let stream = wasapi::Render::open(&back, p.output_profile, event.0)?;
        let render = &stream.client;
        let rec: IAudioCaptureClient = capture.GetService()?;
        let out: IAudioRenderClient = render.GetService()?;
        let cap_max = capture.GetBufferSize()? as usize;
        let capacity = render.GetBufferSize()? as usize;
        if cap_max == 0 || cap_max > RATE || capacity == 0 || capacity > stream.rate {
            return Err("端点のバッファ長が範囲外です".into());
        }
        let capture_period = wasapi::device_period(&capture, RATE)?;
        let mut buffering = Buffering::new(
            p.output_profile,
            stream.rate,
            stream.period,
            capacity,
            capture_period,
        );
        let mut converter = (stream.rate == 44100).then(To44100::new);
        let mut storage = vec![[0.; 2]; buffering.buffer_size(cap_max)];
        let mut fifo = ElasticBuffer::new(&mut storage).map_err(|_| "invalid FIFO size")?;
        let prime = buffering.render_goal() as u32;
        out.GetBuffer(prime)?;
        out.ReleaseBuffer(prime, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        l.rate.store(stream.rate as u32, Relaxed);
        l.period.store(stream.period as u32, Relaxed);
        l.path.store(stream.path as u32, Relaxed);
        if let Ok(latency) = render.GetStreamLatency() {
            if let Ok(us) = u32::try_from(latency / 10) {
                l.stream_latency_us.store(us, Relaxed);
            }
        }
        let _task = bt.then(wasapi::AudioTask::register).flatten();
        let events = [event.0, capture_event.0];
        let active_events = &events[..if capture_driven { 2 } else { 1 }];
        let mut last_render = Instant::now();
        let mut next_capture_poll = last_render;
        let capture_tick = Duration::from_secs_f64(capture_period as f64 / RATE as f64);
        let late_after = Duration::from_secs_f64(1.75 * stream.period as f64 / stream.rate as f64);
        capture.Start()?;
        render.Start()?;
        loop {
            let render_ready = match WaitForMultipleObjects(active_events, false, 250) {
                WAIT_OBJECT_0 => true,
                v if capture_driven && v.0 == WAIT_OBJECT_0.0 + 1 => false,
                WAIT_TIMEOUT => return Err("後方端点からの通知が途切れました".into()),
                _ => return Err("端点イベントに失敗しました".into()),
            };
            if !render_ready && last_render.elapsed() > Duration::from_millis(250) {
                return Err("後方端点からの通知が途切れました".into());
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
            let mut got = 0u32;
            let now = Instant::now();
            let poll_capture = !capture_driven || !render_ready || now >= next_capture_poll;
            if poll_capture {
                next_capture_poll = now + capture_tick;
            }
            for _ in 0..if poll_capture { 8 } else { 0 } {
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
                    if let Some(c) = &mut converter {
                        c.reset();
                    }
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
                got += count;
                rec.ReleaseBuffer(count)?;
                if let Some(reason) = fault {
                    return Err(reason.into());
                }
            }
            buffering.capture_batch(got as usize);
            if !render_ready && got == 0 && !stopping {
                continue;
            }
            let now = Instant::now();
            let interval = now - last_render;
            if render_ready {
                last_render = now;
            }
            let padding = render.GetCurrentPadding()? as usize;
            let free = capacity
                .checked_sub(padding)
                .ok_or("端点のパディングが不正です")?;
            let available = buffering
                .write_frames(padding, fifo.fill(), render_ready, stopping)
                .min(free) as u32;
            if available == 0 {
                continue;
            }
            let previous_underruns = fifo.underruns;
            let source_frames = buffering.source_frames(available as usize);
            if let Some(keep) = buffering.trim_target(fifo.fill(), source_frames) {
                let skipped = fifo.shorten_to(keep);
                l.skipped.fetch_add(skipped as u64, Relaxed);
            }
            fifo.prepare(buffering.target(), source_frames);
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
            let mut next = || {
                gain = stop_fade.next(if stopping { 0. } else { 1. });
                let frame = fifo.frame().map(|x| h3_audio::limit(x * gain));
                feedback.sent(frame);
                frame
            };
            if let Some(c) = &mut converter {
                for v in dst {
                    v.write(c.frame(&mut next).map(h3_audio::limit));
                }
            } else {
                for v in dst {
                    v.write(next());
                }
            }
            out.ReleaseBuffer(available, 0)?;
            let late = bt && render_ready && padding == 0 && interval > late_after;
            if late {
                l.late.fetch_add(1, Relaxed);
            }
            buffering.observe(fifo.underruns != previous_underruns, late, source_frames);
            let submitted = padding + available as usize;
            l.padding.store(submitted as u32, Relaxed);
            l.queued.store(fifo.fill() as u32, Relaxed);
            l.host_frames.store(
                (fifo.fill() + buffering.source_frames(submitted)) as u32,
                Relaxed,
            );
            l.target.store(buffering.target() as u32, Relaxed);
            l.ppm.store(fifo.servo.ppm as i32, Relaxed);
            l.underruns.store(fifo.underruns, Relaxed);
            l.overruns.store(fifo.overruns, Relaxed);
            if stopping && gain == 0. {
                // Let the final faded frames leave the shared-mode stream.
                std::thread::sleep(Duration::from_secs_f64(
                    submitted as f64 / stream.rate as f64,
                ));
                render.Stop()?;
                capture.Stop()?;
                return Ok(());
            }
        }
    }
}
