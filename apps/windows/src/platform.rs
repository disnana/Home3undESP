use crate::{
    capture_timeline::{bridge, CaptureTimeline},
    feedback::Feedback,
    levels::{Front, RearGain},
    render_output::RenderOutput,
    settings::{check_route, Endpoint, OutputProfile, Preset, Routing},
    wasapi,
};
use h3_audio::{Extractor, Mode, Output, RATE};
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
pub(crate) struct Event(pub HANDLE);
impl Event {
    pub fn new() -> WinResult<Self> {
        unsafe { Ok(Self(CreateEventW(None, false, false, None)?)) }
    }
}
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
    pub front_delay_ms: AtomicU32,
    pub front_level: AtomicU32,
    pub rear_boost_db: AtomicU32,
    pub front_host_frames: AtomicU32,
    pub front_rate: AtomicU32,
    pub front_period: AtomicU32,
    pub front_silent_skipped: AtomicU64,
    pub front_underruns: AtomicU64,
    pub front_overflow_dropped: AtomicU64,
    pub overflow_dropped: AtomicU64,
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
            front_delay_ms: p.front_delay_ms.into(),
            front_level: p.front_level.into(),
            rear_boost_db: p.rear_boost_db.into(),
            front_host_frames: 0.into(),
            front_rate: 0.into(),
            front_period: 0.into(),
            front_silent_skipped: 0.into(),
            front_underruns: 0.into(),
            front_overflow_dropped: 0.into(),
            overflow_dropped: 0.into(),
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
    let device = |id: &str| unsafe { e.GetDevice(&HSTRING::from(id)) };
    let source = device(&p.capture)?;
    let back = device(&p.output)?;
    let dual = p.routing == Routing::FrontAndRear;
    let front_device = dual.then(|| device(&p.front_output)).transpose()?;
    let mut ids = vec![p.capture.as_str(), p.output.as_str()];
    if dual {
        ids.push(&p.front_output);
    }
    let watch = crate::notifications::Watch::register(&e, &ids, expected)?;
    let current = defaults()?;
    unsafe {
        let front_info = front_device.as_ref().map(|d| endpoint(d)).transpose()?;
        check_route(
            &endpoint(&source)?,
            &endpoint(&back)?,
            front_info.as_ref(),
            &current,
        )?;
    }
    if &current != expected {
        return Err("開始中に既定端点が変更されました".into());
    }
    let routes = p.routes()?;
    let mut delays = routes.map(|r| vec![0.; r.delay_frames]);
    let mut speakers = routes.map(Output::new);
    let mut engine = Extractor::new();
    let mut boost = RearGain::default();
    let mut feedback = Feedback::default();
    let mut front_feedback = dual.then(Feedback::direct);
    let bt = p.output_profile != OutputProfile::Standard;
    let capture_event = Event::new()?;
    unsafe {
        let (capture, capture_driven) = wasapi::capture(&source, bt.then_some(capture_event.0))?;
        let rec: IAudioCaptureClient = capture.GetService()?;
        let cap_max = capture.GetBufferSize()? as usize;
        if cap_max == 0 || cap_max > RATE {
            return Err("取り込みバッファ長が範囲外です".into());
        }
        let period = wasapi::device_period(&capture, RATE)?;
        let mut rear_storage = Vec::new();
        let mut front_storage = Vec::new();
        let mut rear =
            RenderOutput::open(&back, p.output_profile, cap_max, period, &mut rear_storage)?;
        let mut front = match front_device.as_ref() {
            Some(d) => Some((
                RenderOutput::open(d, p.output_profile, cap_max, period, &mut front_storage)?,
                Front::new(p.front_delay_ms),
            )),
            None => None,
        };
        l.rate.store(rear.stream.rate as u32, Relaxed);
        if let Some((f, _)) = &front {
            l.front_rate.store(f.stream.rate as u32, Relaxed);
            l.front_period.store(f.stream.period as u32, Relaxed);
        }
        l.period.store(rear.stream.period as u32, Relaxed);
        l.path.store(rear.stream.path as u32, Relaxed);
        if let Ok(latency) = rear.stream.client.GetStreamLatency() {
            if let Ok(us) = u32::try_from(latency / 10) {
                l.stream_latency_us.store(us, Relaxed);
            }
        }

        let mut events = vec![rear.event.0];
        if let Some((f, _)) = &front {
            events.push(f.event.0);
        }
        if capture_driven {
            events.push(capture_event.0);
        }
        let _task = bt.then(wasapi::AudioTask::register).flatten();
        let mut next_capture_poll = Instant::now();
        let mut capture_pending = false;
        let mut timeline = CaptureTimeline::default();
        let mut last_input = [0.; 2];
        let capture_tick = Duration::from_secs_f64(period as f64 / RATE as f64);
        capture.Start()?;
        rear.start()?;
        if let Some((f, _)) = &mut front {
            f.start()?;
        }
        loop {
            let wait_ms = if capture_pending { 0 } else { 250 };
            let event = WaitForMultipleObjects(&events, false, wait_ms);
            if event == WAIT_TIMEOUT && !capture_pending {
                return Err("端点からの通知が途切れました".into());
            }
            let first = event.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if event != WAIT_TIMEOUT && first >= events.len() {
                return Err("端点イベントに失敗しました".into());
            }
            // WaitForMultipleObjects consumes only the first signalled auto-reset
            // event. Service the others too even when device periods coincide.
            let ready = |i: usize| first == i || WaitForSingleObject(events[i], 0) == WAIT_OBJECT_0;
            let rear_ready = ready(0);
            let front_ready = dual && ready(1);
            let now = Instant::now();
            let capture_ready = capture_driven && ready(events.len() - 1);
            let poll_capture =
                capture_pending || !capture_driven || capture_ready || now >= next_capture_poll;
            if poll_capture {
                next_capture_poll = now + capture_tick;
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
            let front_level = l.front_level.load(Relaxed) as f32 / 100.;
            boost.set_db(l.rear_boost_db.load(Relaxed));
            if let Some((_, direct)) = &mut front {
                direct.set_delay(l.front_delay_ms.load(Relaxed));
            }

            let mut got = 0;
            let mut packets = 0;
            // Interleave short capture batches with both render deadlines. A
            // still-backlogged client is polled again without waiting an event.
            const BATCH: usize = 2;
            for _ in 0..if poll_capture && !stopping { BATCH } else { 0 } {
                // Shared capture padding indicates whether a packet can be read.
                // It also reports device invalidation when the capture queue is
                // empty, including on drivers that return S_OK/0 for packet size.
                if capture.GetCurrentPadding()? == 0 {
                    break;
                }
                let mut data = ptr::null_mut();
                let mut count = 0;
                let mut flags = 0;
                let mut position = 0;
                rec.GetBuffer(&mut data, &mut count, &mut flags, Some(&mut position), None)?;
                if count == 0 {
                    rec.ReleaseBuffer(0)?;
                    break;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if count as usize > cap_max
                    || (!silent && (data.is_null() || !data.cast::<f32>().is_aligned()))
                {
                    rec.ReleaseBuffer(count)?;
                    return Err("取り込みバッファが不正です".into());
                }
                let samples = if silent {
                    &[][..]
                } else {
                    slice::from_raw_parts(data.cast::<[f32; 2]>(), count as usize)
                };
                let discontinuity = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
                let trusted = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
                let gap = timeline.missing(trusted.then_some(position), count, discontinuity);
                if discontinuity {
                    l.gaps.fetch_add(1, Relaxed);
                }
                if gap.is_none() {
                    rear.reset();
                    if let Some((f, direct)) = &mut front {
                        f.reset();
                        direct.reset();
                    }
                    engine = Extractor::new();
                    for s in &mut speakers {
                        s.reset();
                    }
                }
                let missing = gap.unwrap_or(0);
                let produced = missing + count as usize;
                rear.reserve_packet(produced);
                if let Some((f, _)) = &mut front {
                    f.reserve_packet(produced);
                }
                let start = Instant::now();
                let mut fault = None;
                let captured = samples
                    .iter()
                    .copied()
                    .chain(std::iter::repeat([0.; 2]))
                    .take(count as usize);
                let first = samples.first().copied().unwrap_or([0.; 2]);
                for pair in bridge(last_input, first, missing).chain(captured) {
                    if feedback.captured(pair)
                        || front_feedback.as_mut().is_some_and(|g| g.captured(pair))
                    {
                        fault = Some("出力音の再取り込みを検出しました");
                        break;
                    }
                    let mut scene = engine.frame(pair, mode, amount);
                    if !scene.valid {
                        fault = Some("異常な入力サンプルを検出しました");
                        break;
                    }
                    if let Some((f, _)) = &mut front {
                        f.fifo.push(scene.direct);
                    }
                    scene.ambient = boost.apply(scene.ambient);
                    rear.fifo.push(std::array::from_fn(|c| {
                        speakers[c].frame(&scene, level, &mut delays[c])
                    }));
                }
                l.dsp_ns.store(start.elapsed().as_nanos() as u64, Relaxed);
                last_input = samples.last().copied().unwrap_or([0.; 2]);
                l.frames.store(produced as u32, Relaxed);
                got += produced;
                packets += 1;
                rec.ReleaseBuffer(count)?;
                if let Some(reason) = fault {
                    return Err(reason.into());
                }
            }
            capture_pending = packets == BATCH && capture.GetCurrentPadding()? > 0;
            rear.buffering.capture_batch(got);
            // Match the software portion of the two playout paths in source
            // frames, allowing each endpoint its own driver padding and clock.
            let shared_host = front.as_mut().map(|(f, _)| {
                f.buffering.capture_batch(got);
                rear.buffering.host_goal().max(f.buffering.host_goal())
            });
            rear.service(
                rear_ready,
                got != 0,
                stopping,
                shared_host,
                |v| v,
                |v| feedback.sent(v),
            )?;
            let mut drained = rear.drain_until;
            if let (Some((f, direct)), Some(guard)) = (&mut front, &mut front_feedback) {
                let dry_scale = if front_level > 0. {
                    1. / front_level
                } else {
                    0.
                };
                // WASAPI loopback may stop supplying packets when the player
                // pauses. Clock the delay on render so the last sound plays out.
                f.service(
                    front_ready,
                    got != 0,
                    stopping,
                    shared_host,
                    |v| direct.frame(v, front_level),
                    |v| guard.sent(v.map(|x| x * dry_scale)),
                )?;
                l.front_host_frames.store(f.host_frames() as u32, Relaxed);
                l.front_silent_skipped.store(f.silent_skipped, Relaxed);
                if !stopping {
                    l.front_underruns.store(f.fifo.underruns, Relaxed);
                }
                l.front_overflow_dropped.store(f.overflow_dropped, Relaxed);
                drained = drained.zip(f.drain_until).map(|(a, b)| a.max(b));
            }
            l.padding.store(rear.submitted as u32, Relaxed);
            l.queued.store(rear.fifo.fill() as u32, Relaxed);
            l.host_frames.store(rear.host_frames() as u32, Relaxed);
            l.target.store(rear.fifo_goal(shared_host) as u32, Relaxed);
            l.ppm.store(rear.fifo.servo.ppm as i32, Relaxed);
            // A user stop intentionally drains the FIFO during its fade.
            if !stopping {
                l.underruns.store(rear.fifo.underruns, Relaxed);
            }
            l.overruns.store(rear.fifo.overruns, Relaxed);
            l.skipped.store(rear.silent_skipped, Relaxed);
            l.overflow_dropped.store(rear.overflow_dropped, Relaxed);
            l.late.store(rear.late, Relaxed);
            if let Some(until) = drained {
                std::thread::sleep(until.saturating_duration_since(Instant::now()));
                capture.Stop()?;
                return Ok(());
            }
        }
    }
}
