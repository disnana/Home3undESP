use crate::{feedback::Feedback, settings::*};

#[test]
fn identical_friendly_names_remain_distinguishable_after_reordering() {
    let new = |id: &str, name: &str| Endpoint {
        id: id.into(),
        name: name.into(),
        container: None,
    };
    let mut endpoints = vec![
        new("end-L-12345678}", "Speaker"),
        new("end-R-34567890}", "Speaker"),
        new("end-capture", "Cable"),
    ];
    assert_eq!(endpoints[2].label(&endpoints), "Cable");
    let l = endpoints[0].label(&endpoints);
    let r = endpoints[1].label(&endpoints);
    assert_ne!(l, r);
    endpoints.swap(0, 1);
    assert_eq!(endpoints[0].label(&endpoints), r);
    assert_eq!(endpoints[1].label(&endpoints), l);
    endpoints[0].id = "end-R-12345678}".into();
    assert_ne!(
        endpoints[0].label(&endpoints),
        endpoints[1].label(&endpoints)
    );
}

#[test]
fn routes_reject_same_device_container_and_default_output() {
    let a = Endpoint {
        id: "ABC".into(),
        name: "Front".into(),
        container: Some("1".into()),
    };
    let mut b = Endpoint {
        id: "abc".into(),
        name: "Rear".into(),
        container: Some("2".into()),
    };
    assert_ne!(a.name, b.name);
    assert!(check_route(&a, &b, None, &[]).is_err());
    b.id = "XYZ".into();
    assert!(check_route(&a, &b, None, &["xyz".into()]).is_err());
    assert!(check_route(&a, &b, None, &[]).is_ok());
    let mut front = Endpoint {
        id: "Headphones".into(),
        name: "Front output".into(),
        container: Some("3".into()),
    };
    assert!(check_route(&a, &b, Some(&front), &["xyz".into()]).is_ok());
    for collision in [&a, &b] {
        assert!(check_route(&a, &b, Some(collision), &[]).is_err());
        front.container.clone_from(&collision.container);
        assert!(check_route(&a, &b, Some(&front), &[]).is_err());
    }
    b.container = a.container.clone();
    assert!(check_route(&a, &b, None, &[]).is_err());
}
#[test]
fn preset_roundtrip_rejects_bad_distance_gain_and_delay() {
    let p = Preset::default();
    let mut p: Preset = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
    assert!(p.routes().is_ok());
    p.channels[0].distance = -1.;
    assert!(p.routes().is_err());
    p.channels[0].distance = 1.;
    p.channels[1].delay_ms = f32::INFINITY;
    assert!(p.routes().is_err());
    p.channels[1].delay_ms = 0.;
    p.level = 101;
    assert!(p.routes().is_err());
}
#[test]
fn old_presets_keep_standard_buffering_and_new_ones_select_bluetooth() {
    let p: Preset = serde_json::from_str("{}").unwrap();
    assert_eq!(p.output_profile, OutputProfile::Standard);
    assert_eq!(p.output_profile.period_ms(), None);
    assert_eq!(
        (p.routing, p.front_delay_ms, p.rear_boost_db),
        (Routing::RearOnly, 0, 0)
    );
    let saved = serde_json::to_string(&Preset::default()).unwrap();
    let p: Preset = serde_json::from_str(&saved).unwrap();
    assert_eq!(p.output_profile, OutputProfile::Bluetooth);
    assert_eq!(p.output_profile.period_ms(), Some(4));
    let stable: Preset = serde_json::from_str(r#"{"output_profile":"bluetooth_stable"}"#).unwrap();
    assert_eq!(stable.output_profile.period_ms(), Some(8));
}
#[test]
fn delayed_mirrored_signal_trips_feedback_guard_but_silence_does_not() {
    let mut g = Feedback::default();
    let mut ring = [0.; 48 * 70];
    let mut seed = 135u32;
    let mut detected = false;
    for i in 0..30000 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let x = (seed as f32 / u32::MAX as f32 - 0.5) * 0.2;
        let idx = i % ring.len();
        let old = ring[idx];
        ring[idx] = x;
        g.sent([x, x]);
        if g.captured([-0.3 * old, 0.]) {
            detected = true;
            break;
        }
    }
    assert!(detected);
    let mut g = Feedback::default();
    for _ in 0..30000 {
        g.sent([0.; 2]);
        assert!(!g.captured([0.; 2]));
    }
}

#[test]
fn feedback_guard_handles_submillisecond_offsets_and_channel_swaps() {
    for fraction in [3, 12, 24, 33, 45] {
        let mut g = Feedback::default();
        let mut ring = vec![[0.; 2]; 50 * 48 + fraction];
        let mut seed = 299u32;
        let mut detected = false;
        for i in 0..96000 {
            let sample = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.2
            });
            let slot = i % ring.len();
            let previous = std::mem::replace(&mut ring[slot], sample);
            g.sent(sample);
            if g.captured([-0.25 * previous[1], 0.]) {
                detected = true;
                break;
            }
        }
        assert!(detected, "missed a return delayed by {} frames", ring.len());
    }
}

#[test]
fn direct_guard_allows_a_repeated_dry_phrase_and_detects_an_attenuated_return() {
    let mut seed = 713u32;
    let pattern: Vec<_> = (0..12000)
        .map(|_| {
            std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.4
            })
        })
        .collect();
    for (level, expect_return) in [(1., false), (0.25, true)] {
        let mut guard = Feedback::direct();
        let mut detected = false;
        for i in 0..96000 {
            let input = pattern[i % pattern.len()];
            guard.sent(pattern[(i + pattern.len() - 48 * 40) % pattern.len()]);
            detected |= guard.captured(input.map(|x| x * level));
        }
        assert_eq!(detected, expect_return);
    }
}

#[test]
fn panning_a_repeated_mono_phrase_does_not_trigger_the_direct_guard() {
    let mut seed = 7819u32;
    let phrase: Vec<_> = (0..12000)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed as f32 / u32::MAX as f32 - 0.5) * 0.55
        })
        .collect();
    let pan = |x: f32| [x, 0.25 * x];
    let mut guard = Feedback::direct();
    for i in 0..96000 {
        guard.sent(pan(phrase[(i + phrase.len() - 48 * 40) % phrase.len()]));
        assert!(!guard.captured(pan(phrase[i % phrase.len()])));
    }
}

/// External test source must already be playing stereo audio on the named front.
#[cfg(windows)]
#[test]
#[ignore = "requires two deliberately selected virtual render endpoints"]
fn stream_between_named_virtual_endpoints() {
    use crate::platform::{self, Apartment, Live};
    use std::{
        sync::{atomic::Ordering::Relaxed, Arc},
        thread,
        time::Duration,
    };
    let _apt = Apartment::new(windows::Win32::System::Com::COINIT_MULTITHREADED).unwrap();
    let devices = platform::endpoints().unwrap();
    if std::env::var_os("H3_TEST_LIST_ENDPOINTS").is_some() {
        let names: Vec<_> = devices.iter().map(|d| &d.name).collect();
        println!("H3_ACTIVE_RENDER {}", serde_json::json!(names));
        return;
    }
    for d in &devices {
        println!("Render endpoint: {}", d.name);
    }
    let device = |var: &str| {
        let name = std::env::var(var).expect("set the exact virtual endpoint name");
        devices
            .iter()
            .find(|d| d.name == name)
            .expect("named endpoint missing")
            .id
            .clone()
    };
    let probe = std::env::var_os("H3_TEST_PROBE").is_some();
    let dual = std::env::var_os("H3_TEST_DIRECT").is_some();
    let device_loss = std::env::var("H3_TEST_DEVICE_LOSS").ok();
    if let Some(role) = &device_loss {
        assert!(dual && ["source", "front", "rear"].contains(&role.as_str()));
    }
    let change_delay = std::env::var("H3_TEST_LIVE_DELAY")
        .ok()
        .map(|s| s.parse::<u32>().unwrap());
    let p = Preset {
        mode: if probe { 1 } else { 2 },
        capture: device("H3_TEST_FRONT"),
        output: device("H3_TEST_REAR"),
        routing: if dual {
            Routing::FrontAndRear
        } else {
            Routing::RearOnly
        },
        front_output: if dual {
            device("H3_TEST_DIRECT")
        } else {
            String::new()
        },
        output_profile: match std::env::var("H3_TEST_PROFILE").as_deref() {
            Ok("standard") => OutputProfile::Standard,
            Ok("bluetooth") | Err(_) => OutputProfile::Bluetooth,
            Ok("stable") => OutputProfile::BluetoothStable,
            _ => panic!("unknown virtual test profile"),
        },
        ..Preset::default()
    };
    let profile = p.output_profile;
    let live = Arc::new(Live::new(&p));
    let audio = live.clone();
    let expected = platform::defaults().unwrap();
    let worker =
        thread::spawn(move || platform::play(&p, &audio, &expected).map_err(|e| e.to_string()));
    let mut queue = Vec::new();
    // Endpoints may be cold. Start comparing steady-state samples only after
    // both WASAPI clients are running and the first captured packet arrived.
    for _ in 0..250 {
        if live.frames.load(Relaxed) > 0 || worker.is_finished() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let cpu = h3_metrics::sample().unwrap();
    let start = std::time::Instant::now();
    if device_loss.is_some() {
        assert!(
            live.frames.load(Relaxed) > 0 && !worker.is_finished(),
            "no active WASAPI capture session"
        );
        assert!(
            live.period.load(Relaxed) > 0 && (!dual || live.front_period.load(Relaxed) > 0),
            "requested render endpoints did not initialize"
        );
    }
    if probe || device_loss.is_some() {
        println!("H3_PROBE_READY");
        std::io::Write::flush(&mut std::io::stdout()).unwrap();
    }
    if let Some(role) = device_loss {
        // The controlling test stops the source player, verifies the worker
        // stays alive, then removes one owned endpoint. Never request stop here.
        while !worker.is_finished() && start.elapsed() < Duration::from_secs(25) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            worker.is_finished(),
            "worker is still running after endpoint removal"
        );
        let error = worker
            .join()
            .expect("audio thread panicked")
            .expect_err("audio returned normally without a device-loss error");
        assert!(
            !live.stop.load(Relaxed),
            "a manual stop invalidated the loss trial"
        );
        let hresult = error.to_ascii_lowercase();
        assert!(
            hresult.contains("0x88890004")
                || hresult.contains("0x88890026")
                || error.contains("端点または既定経路が変わりました")
                || error.contains("端点からの通知が途切れました"),
            "unexpected audio error: {error}"
        );
        println!(
            "H3_DEVICE_LOSS_STOP {}",
            serde_json::json!({
                "role": role, "error": error, "captured_block_frames": live.frames.load(Relaxed),
                "rear_period_frames": live.period.load(Relaxed), "front_period_frames": live.front_period.load(Relaxed)
            })
        );
        std::io::Write::flush(&mut std::io::stdout()).unwrap();
        return;
    }
    for i in 0..if probe { 550 } else { 200 } {
        thread::sleep(Duration::from_millis(25));
        if i == 200 {
            if let Some(ms) = change_delay {
                live.front_delay_ms.store(ms, Relaxed);
                live.rear_boost_db.store(6, Relaxed);
            }
        }
        if !probe && i == 65 {
            live.mode.store(1, Relaxed);
        }
        if !probe && i == 130 {
            live.mode.store(2, Relaxed);
        }
        if i >= 40 && live.frames.load(Relaxed) > 0 {
            queue.push(live.host_frames.load(Relaxed));
        }
        if worker.is_finished() {
            break;
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let end_usage = h3_metrics::sample().unwrap();
    let used = end_usage.cpu_100ns - cpu.cpu_100ns;
    live.stop.store(true, Relaxed);
    worker.join().unwrap().unwrap();
    assert!(queue.len() >= 100);
    queue.sort_unstable();
    let ms = |p: usize| queue[(p * queue.len()).div_ceil(100) - 1] as f64 / 48.;
    println!(
        "H3_VIRTUAL {}",
        serde_json::json!({
            "profile": profile, "rate":live.rate.load(Relaxed), "period_frames":live.period.load(Relaxed),
            "path":live.path.load(Relaxed), "host_queue_p50_ms":ms(50), "host_queue_p95_ms":ms(95),
            "fifo_underruns": live.underruns.load(Relaxed), "fifo_overruns": live.overruns.load(Relaxed),
        "late_render_wakes":live.late.load(Relaxed), "skipped_frames":live.skipped.load(Relaxed),
        "rear_capacity_dropped_frames": live.overflow_dropped.load(Relaxed),
        "front_fifo_underruns":live.front_underruns.load(Relaxed),
        "front_capacity_dropped_frames": live.front_overflow_dropped.load(Relaxed),
        "front_silent_shortened_frames": live.front_silent_skipped.load(Relaxed),
        "front_rate": live.front_rate.load(Relaxed),
        "front_period_frames": live.front_period.load(Relaxed),
        "resident_bytes_at_end": end_usage.resident_bytes,
        "dual_output":dual, "applied_front_delay_ms":live.front_delay_ms.load(Relaxed),
        "applied_rear_boost_db":live.rear_boost_db.load(Relaxed),
        "last_fifo_frames":live.queued.load(Relaxed), "last_target_frames":live.target.load(Relaxed),
        "last_driver_frames":live.padding.load(Relaxed), "capture_discontinuities":live.gaps.load(Relaxed),
            "process_cpu_one_core_pct": used as f64 / 100000. / elapsed, "samples":queue.len()
        })
    );
}

#[test]
fn shared_tone_with_independent_noise_is_not_a_mirror() {
    let mut g = Feedback::default();
    let mut seed = 159u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed as f32 / u32::MAX as f32 - 0.5) * 0.04
    };
    for i in 0..96000 {
        let tone = (std::f32::consts::TAU * 389. * i as f32 / 48000.).sin() * 0.2;
        g.sent([0.13 * (tone + noise()), 0.12 * (tone + noise())]);
        assert!(!g.captured([tone + noise(), tone + noise()]));
    }
}
