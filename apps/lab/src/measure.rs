use crate::{
    signals::{Noise, Source, SEED},
    Result,
};
use h3_audio::{compile_layout, Bus, Extractor, Mode, Output, Route, Speaker, RATE};
use h3_link::{JitterBuffer, MasterPeer, NodePeer, AUDIO_BYTES, FRAMES};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Sha256, Sha512};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs,
    hint::black_box,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};

struct Count;
static ALLOCS: AtomicU64 = AtomicU64::new(0);
// System retains ownership and receives exactly the layout/pointer from Rust.
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, s: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        unsafe { System.realloc(p, l, s) }
    }
}
#[global_allocator]
static A: Count = Count;

fn stats(ns: &mut [u64], deadline: u64) -> Value {
    ns.sort_unstable();
    let q = |p: usize| ns[(ns.len() * p).div_ceil(1000).max(1) - 1];
    json!({
        "mean_ns": ns.iter().sum::<u64>() as f64/ns.len() as f64,
        "p50_ns": q(500),
        "p95_ns": q(950),
        "p99_ns": q(990),
        "p99_9_ns": q(999),
        "max_ns": ns.last(),
        "deadline_ns": deadline,
        "misses": ns.iter().filter(|&&v|v>deadline).count(),
    })
}
fn dsp(block: usize, count: usize, mode: Mode, blocks: usize) -> Value {
    let mut src = Source::new();
    let input = (0..block * 17).map(|_| src.next()).collect::<Vec<_>>();
    let speakers = (0..count)
        .map(|i| {
            let a = std::f32::consts::TAU * (i as f32 + 0.5) / count as f32;
            Speaker {
                xyz: [a.sin(), a.cos(), 0.],
                bus: Bus::Ambient,
                trim: 1.,
                delay_ms: 2.,
            }
        })
        .collect::<Vec<_>>();
    let mut routes = vec![Route::default(); count];
    compile_layout(&speakers, &mut routes).unwrap();
    let mut delays = routes
        .iter()
        .map(|r| vec![0.; r.delay_frames])
        .collect::<Vec<_>>();
    let delay_bytes = delays.iter().map(|v| v.len() * 4).sum::<usize>();
    let mut outputs = routes.into_iter().map(Output::new).collect::<Vec<_>>();
    let mut e = Extractor::new();
    let mut process = |i: usize| {
        let base = i % 17 * block;
        for &x in &input[base..base + block] {
            let scene = e.frame(x, mode, 0.8);
            for (o, d) in outputs.iter_mut().zip(&mut delays) {
                black_box(o.frame(&scene, 0.12, d));
            }
        }
    };
    for i in 0..100 {
        process(i);
    }
    let mut ns = vec![0; blocks];
    let alloc0 = ALLOCS.load(Relaxed);
    for (i, t) in ns.iter_mut().enumerate() {
        let start = Instant::now();
        process(i);
        *t = start.elapsed().as_nanos() as u64;
    }
    let allocations = ALLOCS.load(Relaxed) - alloc0;
    // Windows can charge process time in scheduling ticks. Short per-block
    // trials finish before a single tick, so measure CPU in a separate batch.
    let cpu0 = h3_metrics::sample();
    let wall = Instant::now();
    let mut cpu_blocks = 0usize;
    loop {
        for i in cpu_blocks..cpu_blocks + 128 {
            process(i);
        }
        cpu_blocks += 128;
        if wall.elapsed().as_millis() >= 400 {
            break;
        }
    }
    let elapsed = wall.elapsed().as_secs_f64();
    let end = h3_metrics::sample();
    let rss = end.as_ref().map(|v| v.peak_resident_bytes);
    let cpu = end
        .as_ref()
        .zip(cpu0)
        .and_then(|(b, a)| b.cpu_100ns.checked_sub(a.cpu_100ns))
        .filter(|ticks| *ticks > 0);
    let cpu_seconds = cpu.map(|ticks| ticks as f64 / 1e7);
    let deadline = (block as u64 * 1_000_000_000) / RATE as u64;
    json!({
        "block": block,
        "speakers": count,
        "mode": format!("{mode:?}"),
        "blocks": ns.len(),
        "timing": stats(&mut ns,deadline),
        "allocations": allocations,
        "delay_storage_bytes": delay_bytes,
        "peak_rss_bytes": rss,
        "cpu_trial_blocks": cpu_blocks,
        "cpu_trial_wall_seconds": elapsed,
        "cpu_trial_time_100ns": cpu,
        "process_cpu_pct_one_core": cpu_seconds.map(|v|100.*v/elapsed),
        "cpu_pct_realtime_budget": cpu_seconds.map(|v|100.*v*RATE as f64/(block*cpu_blocks) as f64),
    })
}

fn quality(mode: Mode) -> Value {
    let mut results = Vec::new();
    for (signal, hz) in [
        ("silence", 0.),
        ("mono", 440.),
        ("panned", 440.),
        ("hard_left", 440.),
        ("anti", 80.),
        ("anti", 440.),
        ("anti", 2000.),
        ("anti", 8000.),
        ("multitone", 997.),
        ("noise", 0.),
        ("impulse", 0.),
    ] {
        let mut e = Extractor::new();
        let mut noise = Noise(SEED);
        let mut energy = [0.; 2];
        let mut cross = 0.;
        let mut peak = 0.0_f32;
        let mut clipped = 0u32;
        let mut phases = [0.0f64; 2];
        let mut first = None;
        let mut ein = 0.;
        let mut routes = [Route::default(); 2];
        compile_layout(&Speaker::rear_pair(), &mut routes).unwrap();
        let mut outs = routes.map(Output::new);
        for i in 0..RATE {
            let a = std::f64::consts::TAU * hz * i as f64 / RATE as f64;
            let x = 0.5 * a.sin() as f32;
            let f = match signal {
                "silence" => [0.; 2],
                "mono" => [x, x],
                "panned" => [x, 0.5 * x],
                "hard_left" => [x, 0.],
                "anti" => [x, -x],
                "noise" => [noise.next() * 0.5, noise.next() * 0.5],
                "impulse" => {
                    if i == RATE / 2 {
                        [0.8, -0.8]
                    } else {
                        [0.; 2]
                    }
                }
                _ => [x, 0.5 * (a * 2.).sin() as f32],
            };
            let scene = e.frame(f, mode, 1.);
            let y: [f32; 2] = std::array::from_fn(|c| outs[c].frame(&scene, 1., &mut []));
            if i >= RATE / 2 {
                ein += f[0] as f64 * f[0] as f64;
                if y[0].abs() > 1e-7 {
                    first.get_or_insert(i - RATE / 2);
                }
                for c in 0..2 {
                    energy[c] += f64::from(y[c]).powi(2);
                    peak = peak.max(y[c].abs());
                    clipped += u32::from(y[c].abs() >= h3_audio::CEILING);
                }
                cross += y[0] as f64 * y[1] as f64;
                phases[0] += y[0] as f64 * a.cos();
                phases[1] += y[0] as f64 * a.sin();
            }
        }
        results.push(json!({
            "mode": format!("{mode:?}"),
            "signal": signal,
            "tone_hz": hz,
            "peak": peak,
            "limited_samples": clipped,
            "left_rms": (energy[0]/24000.).sqrt(),
            "left_gain_db": if ein>0. && energy[0]>0.{Some(10.*(energy[0]/ein).log10())}else{None},
            "lr_correlation": if energy[0]*energy[1]>0.{Some(cross/(energy[0]*energy[1]).sqrt())}else{None},
            "left_phase_deg": if hz>0. && energy[0]>1e-15{Some(phases[0].atan2(phases[1]).to_degrees())}else{None},
            "impulse_onset_frames": if signal=="impulse"{first}else{None},
        }));
    }
    json!(results)
}
fn latency(mode: Mode, delay_ms: f32) -> Value {
    // Difference of two initially identical, warmed systems. A small unilateral
    // impulse separates algorithmic onset from initial mute and adaptation.
    let mut speaker = Speaker::rear_pair()[0];
    speaker.delay_ms = delay_ms;
    let mut route = [Route::default()];
    compile_layout(&[speaker], &mut route).unwrap();
    let mut paths = [(); 2].map(|_| {
        (
            Extractor::new(),
            Output::new(route[0]),
            vec![0.; route[0].delay_frames],
        )
    });
    let mut src = Source::new();
    let mut onset = None;
    for n in 0..8192 {
        let x = src.next();
        let mut y = [0.; 2];
        for (i, (e, o, d)) in paths.iter_mut().enumerate() {
            let mut f = x;
            if n == 4096 && i == 1 {
                f[0] += 0.1;
            }
            y[i] = o.frame(&e.frame(f, mode, 1.), 0.12, d);
        }
        if n >= 4096 && (y[0] - y[1]).abs() > 1e-7 {
            onset = Some(n - 4096);
            break;
        }
    }
    json!({"mode":format!("{mode:?}"),"configured_delay_ms":delay_ms,"differential_onset_frames":onset})
}
fn auth() -> Value {
    let payload = [0x55; AUDIO_BYTES - 16];
    let key = [0x53; 32];
    // Pre-keyed contexts, exactly the audio header + PCM covered on the wire.
    macro_rules! trial {
        ($hash:ty) => {{
            let ctx = Hmac::<$hash>::new_from_slice(&key).unwrap();
            let mut times = vec![0; 4000];
            for ns in &mut times {
                let t = Instant::now();
                let mut m = ctx.clone();
                m.update(black_box(&payload));
                black_box(m.finalize().into_bytes());
                *ns = t.elapsed().as_nanos() as u64;
            }
            stats(&mut times, 2_500_000)
        }};
    }
    json!({"input_bytes":payload.len(),"operation":"tag generation, pre-keyed","HMAC-SHA256":trial!(Sha256),"HMAC-SHA512":trial!(Sha512)})
}

pub(crate) fn simulate(ppm: i32, impaired: bool) -> Value {
    let key = [0x63; 32];
    let mut m = MasterPeer::new(&key);
    let mut node = NodePeer::new(&key, [1; 16]);
    let h = node.poll(0, || [2; 16]).unwrap();
    let o = m.control(&h, 0, || [3; 16]).unwrap();
    assert!(node.offer(&o, 0));
    m.control(&node.poll(0, || [4; 16]).unwrap(), 0, || [5; 16]);
    let session = m.session(0).unwrap();
    let mut jitter = JitterBuffer::new();
    let mut events = Vec::new();
    let mut noise = Noise(SEED);
    let total = 400 * 100;
    let mut dropped = 0;
    let mut duplicates = 0;
    for seq in 0..total as u64 {
        if impaired && seq % 113 == 50 {
            dropped += 1;
            continue;
        }
        let variation = if impaired {
            ((noise.next() + 1.) * 1300.) as u64 + u64::from(seq % 79 == 19) * 6000
        } else {
            0
        };
        let time = seq * 2500 + 3500 + variation;
        events.push((time, seq));
        if impaired && seq % 97 == 33 {
            events.push((time + 200, seq));
            duplicates += 1;
        }
    }
    events.sort_unstable();
    let mut pos = 0;
    let mut wire = [0; AUDIO_BYTES];
    let mut reordered = 0;
    let mut hi = 0;
    let mut rejected = 0;
    let mut peak_fill = 0;
    let mut peak_target = 0;
    let mut corr = 0.;
    let mut tail = 0;
    let mut first = None;
    let alloc0 = ALLOCS.load(Relaxed);
    for i in 0..total {
        let now = (i as f64 * 2500. / (1. + ppm as f64 / 1e6)) as u64;
        while pos < events.len() && events[pos].0 <= now {
            let (arrival, seq) = events[pos];
            pos += 1;
            session.seal(seq, &[[8192, -4096]; FRAMES], &mut wire);
            if let Some((s, data)) = node.audio(&wire, arrival / 1000) {
                reordered += usize::from(s < hi);
                hi = hi.max(s);
                jitter.insert(s, data, arrival);
            } else {
                rejected += 1;
            }
        }
        peak_fill = peak_fill.max(jitter.span_frames());
        peak_target = peak_target.max(jitter.target_frames());
        jitter.prepare(FRAMES);
        for n in 0..FRAMES {
            let v = jitter.frame();
            if v[0] > 0. {
                first.get_or_insert(i * FRAMES + n);
            }
            black_box(v);
        }
        if i > total - 4000 {
            corr += jitter.correction_ppm() as f64;
            tail += 1;
        }
    }
    let hot_allocations = ALLOCS.load(Relaxed) - alloc0;
    let mean = corr / tail as f64;
    json!({
        "loop_allocations": hot_allocations,
        "scheduled_unprocessed": events.len()-pos,
        "model": "virtual 100 s, 3.5 ms base transit",
        "receiver_clock_ppm": ppm,
        "impaired": impaired,
        "injected_loss": dropped,
        "injected_duplicates": duplicates,
        "replay_rejected": rejected,
        "reordered": reordered,
        "concealed_packets": jitter.lost,
        "late_packets": jitter.late,
        "resyncs": jitter.resyncs,
        "peak_span_frames": peak_fill,
        "peak_target_frames": peak_target,
        "first_output_frame": first,
        "correction_mean_last_10s_ppm": mean,
        "residual_ppm": mean+ppm as f64,
    })
}

pub fn run(path: &str, blocks: usize) -> Result<()> {
    let mut runs = Vec::new();
    for m in [Mode::MidSide, Mode::Adaptive] {
        for block in [64, 120, 256, 512] {
            for n in [2, 4, 8] {
                runs.push(dsp(block, n, m, blocks));
            }
        }
    }
    let latency: Vec<_> = [Mode::MidSide, Mode::Adaptive]
        .into_iter()
        .flat_map(|m| [0., 10.].map(|d| latency(m, d)))
        .collect();
    let cpu_model = std::env::var("PROCESSOR_IDENTIFIER").ok().or_else(|| {
        fs::read_to_string("/proc/cpuinfo")
            .ok()?
            .lines()
            .find_map(|line| {
                line.strip_prefix("model name")?
                    .split_once(':')
                    .map(|(_, v)| v.trim().to_string())
            })
    });
    let report = json!({
        "schema": 1,
        "cpu_model": cpu_model,
        "latency": latency,
        "host_os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "rate_hz": RATE,
        "seed": SEED,
        "profile": if cfg!(debug_assertions){"debug"}else{"release"},
        "extractor_bytes": size_of::<Extractor>(),
        "jitter_bytes": size_of::<JitterBuffer>(),
        "dsp": runs,
        "quality": [quality(Mode::MidSide),quality(Mode::Adaptive)],
        "auth": auth(),
        "network": [simulate(-300,false),simulate(300,false),simulate(300,true)],
    });
    fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    println!("Wrote {path}");
    Ok(())
}
