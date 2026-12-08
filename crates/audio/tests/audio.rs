use h3_audio::*;

#[test]
fn finite_limited_under_hot_noise_and_mode_changes() {
    let mut engine = Extractor::new();
    let mut routes = [Route::default(); 2];
    compile_layout(&Speaker::rear_pair(), &mut routes).unwrap();
    let mut outputs = routes.map(Output::new);
    let mut rnd = 0x8153_u32;
    let mut peak = 0.0_f32;
    for i in 0..48000 {
        let f = std::array::from_fn(|_| {
            rnd = rnd.wrapping_mul(1664525).wrapping_add(1013904223);
            8. * (rnd as f32 / u32::MAX as f32 - 0.5)
        });
        let scene = engine.frame(
            f,
            [Mode::Adaptive, Mode::Off, Mode::MidSide][(i / 5000) % 3],
            1.,
        );
        for out in &mut outputs {
            let v = out.frame(&scene, 1., &mut []);
            assert!(v.is_finite() && v.abs() <= CEILING);
            peak = peak.max(v.abs());
        }
    }
    assert_eq!(peak, CEILING);
}

fn energy(pair: [f32; 2], mode: Mode) -> f32 {
    let mut e = Extractor::new();
    let mut sum = 0.;
    for i in 0..9600 {
        let x = (i as f32 * 0.31).sin();
        let s = e.frame(pair.map(|a| a * x), mode, 1.);
        if i > 4800 {
            sum += s.ambient[0] * s.ambient[0];
        }
    }
    sum / 4800.
}
#[test]
fn rejects_centered_and_panned_primary_preserves_antiphase() {
    assert!(energy([1., 1.], Mode::Adaptive) < 1e-9);
    assert!(energy([1., 0.4], Mode::Adaptive) < 1e-7);
    assert!(energy([1., 0.4], Mode::MidSide) > 0.01);
    assert!(energy([1., -1.], Mode::Adaptive) > 0.05);
    assert_eq!(energy([0., 0.], Mode::Adaptive), 0.);
}
#[test]
fn faults_clear_delayed_audio_and_rearm_fade() {
    let mut s = Speaker::rear_pair()[0];
    s.bus = Bus::Direct;
    s.delay_ms = 1.;
    let mut r = [Route::default()];
    compile_layout(&[s], &mut r).unwrap();
    assert_eq!(r[0].delay_frames, 48);
    let mut out = Output::new(r[0]);
    let mut delay = [0.; 48];
    let mut e = Extractor::new();
    let loud = e.frame([0.5, 0.5], Mode::Adaptive, 1.);
    for _ in 0..600 {
        out.frame(&loud, 1., &mut delay);
    }
    for invalid in [f32::NAN, f32::INFINITY, 20.] {
        let fault = e.frame([invalid, 0.], Mode::Adaptive, 1.);
        assert!(!fault.valid);
        assert_eq!(out.frame(&fault, 1., &mut delay), 0.);
        for _ in 0..48 {
            assert_eq!(out.frame(&loud, 1., &mut delay), 0.);
        }
    }
    assert_eq!(out.frame(&loud, f32::NAN, &mut delay), 0.);
    assert!(!e.frame([0.; 2], Mode::Adaptive, f32::NAN).valid);
}
#[test]
fn arbitrary_layout_normalizes_power_per_virtual_source() {
    let mut speakers = vec![Speaker::rear_pair()[0]; 7];
    for (i, s) in speakers.iter_mut().enumerate() {
        s.xyz = [i as f32, 1., 0.];
        s.bus = Bus::Direct;
    }
    let mut routes = vec![Route::default(); 7];
    compile_layout(&speakers, &mut routes).unwrap();
    let scene = Scene {
        direct: [0.25, 0.],
        ambient: [0.; 2],
        valid: true,
    };
    let mut power = 0.;
    for r in routes {
        let mut delay = vec![0.; r.delay_frames];
        let mut o = Output::new(r);
        let mut v = 0.;
        for _ in 0..(600 + delay.len()) {
            v = o.frame(&scene, 1., &mut delay);
        }
        power += v * v;
    }
    assert!((power - 0.0625).abs() < 1e-5);
    speakers[1].xyz[0] = f32::NAN;
    assert!(compile_layout(&speakers, &mut [Route::default(); 7]).is_err());
}
#[test]
fn elastic_buffer_handles_overrun_starvation_and_restart() {
    let mut storage = [[0.; 2]; 10];
    let mut queue = ElasticBuffer::new(&mut storage).unwrap();
    for _ in 0..12 {
        queue.push([0.25; 2]);
    }
    assert_eq!(queue.overruns, 1);
    assert_eq!(queue.fill(), 2);
    for _ in 0..6 {
        queue.push([0.25; 2]);
    }
    queue.prepare(6, 4);
    assert!(queue.frame()[0] > 0.);
    for _ in 0..600 {
        let v = queue.frame();
        assert!(v[0].abs() <= CEILING);
    }
    assert_eq!(queue.underruns, 1);
    assert_eq!(queue.frame(), [0.; 2]);
}
#[test]
fn off_fades_to_silence() {
    let mut e = Extractor::new();
    for _ in 0..1000 {
        e.frame([1., -1.], Mode::MidSide, 1.);
    }
    let first = e.frame([1., -1.], Mode::Off, 1.).ambient[0];
    assert!(first.abs() > 0.1);
    for _ in 0..512 {
        e.frame([1., -1.], Mode::Off, 1.);
    }
    assert_eq!(e.frame([1., -1.], Mode::Off, 1.).ambient, [0.; 2]);
}

#[test]
fn shortening_a_wrapped_fifo_crossfades_from_the_old_read_position() {
    let mut storage = [[0.; 2]; 512];
    let mut q = ElasticBuffer::new(&mut storage).unwrap();
    for _ in 0..500 {
        q.push([-0.4; 2]);
    }
    q.prepare(500, 96);
    for _ in 0..490 {
        q.frame();
    }
    // The two read windows cross the physical end of the ring.
    for _ in 0..120 {
        q.push([-0.4; 2]);
    }
    for _ in 0..230 {
        q.push([0.4; 2]);
    }
    let dropped = q.shorten_to(128);
    assert_eq!(dropped, 232);
    assert_eq!(q.fill(), 128);
    let mut prev = -0.4;
    for _ in 0..100 {
        let y = q.frame()[0];
        assert!((y - prev).abs() < 0.012);
        prev = y;
    }
    assert!((prev - 0.4).abs() < 1e-4);
    assert_eq!(q.underruns, 0);
}

#[test]
fn silence_recovery_preserves_even_an_isolated_quiet_sample_in_either_lane() {
    let mut storage = [[0.; 2]; 64];
    let mut q = ElasticBuffer::new(&mut storage).unwrap();
    for _ in 0..56 {
        q.push([0.; 2]);
    }
    q.prepare(48, 8);
    for _ in 0..48 {
        q.frame();
    }
    for _ in 0..24 {
        q.push([0.; 2]);
    }
    q.push([0., 1e-9]);
    for _ in 0..15 {
        q.push([0.; 2]);
    }
    assert_eq!(q.shorten_silence_to(8), 0);
    assert_eq!(q.shorten_silence_to(24), 24);
    assert_eq!(q.fill(), 24);
    assert_eq!(q.shorten_silence_to(16), 0); // Landing frame contains the marker.
}
