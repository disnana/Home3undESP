use h3_link::*;

fn peers() -> (MasterPeer, NodePeer) {
    let key = [37; 32];
    let mut m = MasterPeer::new(&key);
    let mut n = NodePeer::new(&key, [1; 16]);
    let h = n.poll(0, || [2; 16]).unwrap();
    let o = m.control(&h, 0, || [3; 16]).unwrap();
    assert!(n.offer(&o, 0));
    m.control(&n.poll(0, || [4; 16]).unwrap(), 0, || [5; 16]);
    (m, n)
}
#[test]
fn authenticates_every_field_and_preserves_replay_state_on_failure() {
    let (m, mut n) = peers();
    let mut raw = [0; AUDIO_BYTES];
    m.session(0)
        .unwrap()
        .seal(100, &[[321, -456]; FRAMES], &mut raw);
    for i in [0, 3, 4, 12, 20, 30, AUDIO_BYTES - 1] {
        let mut bad = raw;
        bad[i] ^= 1;
        assert!(n.audio(&bad, 1).is_none());
    }
    for len in [0, 1, 28, AUDIO_BYTES - 1] {
        assert!(n.audio(&raw[..len], 1).is_none());
    }
    assert_eq!(n.audio(&raw, 1).unwrap().1[..4], [65, 1, 56, 254]);
    assert!(n.audio(&raw, 2).is_none());
    for seq in [99, 40, 101] {
        m.session(0).unwrap().seal(seq, &[[0; 2]; FRAMES], &mut raw);
        assert_eq!(n.audio(&raw, 1).unwrap().0, seq);
    }
    m.session(0).unwrap().seal(36, &[[0; 2]; FRAMES], &mut raw);
    assert!(n.audio(&raw, 1).is_none());
}
#[test]
fn forged_hellos_do_not_consume_valid_allowance_or_evict_peer() {
    let key = [21; 32];
    let mut m = MasterPeer::new(&key);
    let mut n = NodePeer::new(&key, [1; 16]);
    let h = n.poll(0, || [2; 16]).unwrap();
    let mut bad = h;
    bad[51] ^= 1;
    for _ in 0..100 {
        assert!(m.control(&bad, 0, || panic!()).is_none());
    }
    let o = m.control(&h, 0, || [3; 16]).unwrap();
    assert!(m.control(&h, 100, || panic!()).is_none());
    assert!(n.offer(&o, 0));
    let confirm = n.poll(0, || [4; 16]).unwrap();
    m.control(&confirm, 1, || panic!());
    assert!(m.control(&h, 400, || panic!()).is_none());
    m.control(&confirm, 401, || panic!());
    let mut raw = [0; AUDIO_BYTES];
    m.session(402).unwrap().seal(7, &[[0; 2]; FRAMES], &mut raw);
    assert!(n.audio(&raw, 402).is_some());
}
#[test]
fn reconnect_rekeys_and_old_control_and_audio_cannot_resume_session() {
    let (mut m, mut n) = peers();
    let mut raw = [0; AUDIO_BYTES];
    m.session(0).unwrap().seal(8, &[[0; 2]; FRAMES], &mut raw);
    assert!(n.audio(&raw, 0).is_some());
    let heartbeat = n.poll(400, || panic!()).unwrap();
    m.control(&heartbeat, 400, || panic!());
    m.control(&heartbeat, 3000, || panic!());
    assert!(m.session(3401).is_none());
    let hello = n.poll(3500, || [7; 16]).unwrap();
    assert!(!n.connected());
    let offer = m.control(&hello, 3500, || [8; 16]).unwrap();
    assert!(n.offer(&offer, 3500));
    m.control(&n.poll(3500, || panic!()).unwrap(), 3500, || panic!());
    assert!(n.audio(&raw, 3500).is_none());
    m.session(3501)
        .unwrap()
        .seal(0, &[[0; 2]; FRAMES], &mut raw);
    assert!(n.audio(&raw, 3501).is_some());
}
#[test]
fn reorder_loss_and_jitter_growth_are_bounded() {
    let mut j = JitterBuffer::new();
    let pcm = [0x18; FRAMES * 4];
    for seq in [2, 0, 1, 4, 5, 6, 7] {
        assert!(j.insert(seq, &pcm, seq * 2500));
    }
    assert!(!j.insert(5, &pcm, 20000));
    assert_eq!(j.span_frames(), 8 * FRAMES);
    for _ in 0..9 {
        j.prepare(FRAMES);
        for _ in 0..FRAMES {
            assert!(j.frame()[0].is_finite());
        }
    }
    assert_eq!(j.lost, 1);
    assert!(!j.insert(1, &pcm, 25000));
    j.reset();
    for seq in 0..12 {
        j.insert(seq, &pcm, seq * 2500 + seq % 2 * 5000);
    }
    assert!(j.target_frames() > 3 * FRAMES && j.target_frames() < SLOTS * FRAMES);
    j.insert(100, &pcm, 90000);
    assert_eq!(j.resyncs, 1);
    assert_eq!(j.span_frames(), FRAMES);
}

#[test]
fn authenticated_clock_uses_midpoint_and_rejects_replayed_estimates() {
    let (mut m, mut n) = peers();
    let mut raw = [0; AUDIO_BYTES];
    m.session(0)
        .unwrap()
        .seal(4000, &[[12; 2]; FRAMES], &mut raw);
    assert!(n.audio(&raw, 1000).is_some());
    let ping = n.poll(1000, || panic!()).unwrap();
    let pong = m
        .control_at(&ping, 1003, Some(11_003_000), || panic!())
        .unwrap();
    let mut bad = pong;
    bad[20] ^= 1;
    assert!(!n.timing(&bad, 1006));
    assert!(n.timing(&pong, 1006));
    assert_eq!(n.source_offset_us(1006), Some(10_000_000));
    assert!(!n.timing(&pong, 1008));
    assert_eq!(n.source_offset_us(4000), None);
}

#[test]
fn different_transit_and_join_times_share_a_source_frame_deadline() {
    let mut nodes = [JitterBuffer::new(), JitterBuffer::new()];
    for tick in 0..160u64 {
        for (i, (join, transit)) in [(0, 1), (30, 3)].into_iter().enumerate() {
            if tick >= join + transit {
                let seq = tick - transit;
                nodes[i].insert(seq, &[12; FRAMES * 4], tick * 2500);
            }
            nodes[i].prepare_at(FRAMES, Some(tick * 2500));
            for _ in 0..FRAMES {
                nodes[i].frame();
            }
        }
        if tick >= 42 {
            assert_eq!(nodes[0].next_sample(), nodes[1].next_sample());
            assert_eq!(nodes[0].next_sample(), Some((tick + 1 - 8) * FRAMES as u64));
        }
    }
}
