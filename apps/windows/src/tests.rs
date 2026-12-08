use crate::{feedback::Feedback, settings::*};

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
    assert!(check_route(&a, &b, &[]).is_err());
    b.id = "XYZ".into();
    assert!(check_route(&a, &b, &["xyz".into()]).is_err());
    assert!(check_route(&a, &b, &[]).is_ok());
    b.container = a.container.clone();
    assert!(check_route(&a, &b, &[]).is_err());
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
    let p = Preset {
        capture: device("H3_TEST_FRONT"),
        output: device("H3_TEST_REAR"),
        ..Preset::default()
    };
    let live = Arc::new(Live::new(&p));
    let audio = live.clone();
    let expected = platform::defaults().unwrap();
    let worker =
        thread::spawn(move || platform::play(&p, &audio, &expected).map_err(|e| e.to_string()));
    thread::sleep(Duration::from_secs(1));
    live.mode.store(1, Relaxed);
    thread::sleep(Duration::from_secs(1));
    live.mode.store(2, Relaxed);
    thread::sleep(Duration::from_secs(1));
    live.stop.store(true, Relaxed);
    worker.join().unwrap().unwrap();
    println!(
        "frames={} queue={} underruns={} capacity_overruns={}",
        live.frames.load(Relaxed),
        live.queued.load(Relaxed),
        live.underruns.load(Relaxed),
        live.overruns.load(Relaxed)
    );
    assert!(live.frames.load(Relaxed) > 0);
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
