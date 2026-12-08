#![no_std]
use core::panic::PanicInfo;
use h3_audio::{
    compile_layout, Bus, Extractor, Mode, Output, Route, Speaker, CEILING, DEFAULT_GAIN,
};
use h3_link::{JitterBuffer, Key, MasterPeer, NodePeer, Nonce, Pcm, AUDIO_BYTES, FRAMES};

unsafe extern "C" {
    fn h3_abort() -> !;
    fn h3_random(dst: *mut u8, n: usize);
    fn h3_time_us() -> u64;
    fn h3_adc(dst: *mut i32) -> bool;
    fn h3_dac(src: *const i32) -> bool;
    fn h3_enqueue(block: *const Block) -> bool;
    fn h3_take(block: *mut Block) -> bool;
    fn h3_send(audio: bool, peer: usize, src: *const u8, n: usize);
    fn h3_recv(audio: bool, peer: *mut usize, dst: *mut u8, n: usize) -> i32;
    fn h3_yield();
}
#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    unsafe { h3_abort() }
}
fn random() -> Nonce {
    let mut bytes = [0; 16];
    unsafe { h3_random(bytes.as_mut_ptr(), bytes.len()) };
    bytes
}
fn us() -> u64 {
    unsafe { h3_time_us() }
}
const PEERS: usize = 2;

// Repr(C) structures also appear in board.h. Storage is owned by each caller.
#[repr(C)]
pub struct Config {
    role: u32,
    peers: u32,
    keys: [Key; PEERS],
    bus: [u8; PEERS],
    gain_percent: u8,
    mode: u8,
}
#[repr(C)]
struct Block {
    seq: u64,
    arrival: u64,
    clock_offset: i64,
    epoch: u32,
    pcm: [Pcm; PEERS],
}
const _: () =
    assert!(core::mem::size_of::<Config>() == 76 && core::mem::offset_of!(Block, pcm) == 28);
impl Block {
    fn empty() -> Self {
        Self {
            seq: 0,
            arrival: 0,
            clock_offset: i64::MIN,
            epoch: 0,
            pcm: [[[0; 2]; FRAMES]; PEERS],
        }
    }
}

fn pair(bus: u8) -> [Speaker; 2] {
    let mut speakers = Speaker::rear_pair();
    if bus == 1 {
        for s in &mut speakers {
            s.bus = Bus::Direct;
            s.xyz[1] = 1.;
        }
    }
    speakers
}
fn sample(v: f32) -> i16 {
    (h3_audio::limit(v) * 32767.) as i16
}

fn master_audio(c: &Config) -> bool {
    let mut layout = [Speaker::rear_pair()[0]; 4];
    for (i, b) in c.bus[..c.peers as usize].iter().enumerate() {
        layout[i * 2..i * 2 + 2].copy_from_slice(&pair(*b));
    }
    let mut routes = [Route::default(); 4];
    let channels = c.peers as usize * 2;
    if compile_layout(&layout[..channels], &mut routes[..channels]).is_err() {
        return false;
    }
    let mut outputs = routes.map(Output::new);
    let mut engine = Extractor::new();
    let mode = if c.mode == 1 {
        Mode::MidSide
    } else {
        Mode::Adaptive
    };
    let mut input = [[0i32; 2]; FRAMES];
    let mut block = Block::empty();
    loop {
        if !unsafe { h3_adc(input.as_mut_ptr().cast()) } {
            return false;
        }
        for (j, frame) in input.iter().enumerate() {
            let scene = engine.frame(frame.map(|x| x as f32 / 2147483648.), mode, 0.65);
            for (ch, o) in outputs[..channels].iter_mut().enumerate() {
                block.pcm[ch / 2][j][ch % 2] =
                    sample(o.frame(&scene, c.gain_percent as f32 / 100., &mut []));
            }
        }
        block.arrival = us().saturating_sub(2500);
        // Queue full: drop a block, preserve the capture timestamp.
        unsafe { h3_enqueue(&block) };
        block.seq += 1;
    }
}
fn master_network(c: &Config) {
    let mut peers = c.keys.map(|k| MasterPeer::new(&k));
    let mut block = Block::empty();
    let mut datagram = [0; AUDIO_BYTES + 1];
    loop {
        let now = us() / 1000;
        if unsafe { h3_take(&mut block) } {
            let mut raw = [0; AUDIO_BYTES];
            for (i, peer) in peers[..c.peers as usize].iter().enumerate() {
                if peer
                    .session(now)
                    .is_some_and(|s| s.seal(block.seq, &block.pcm[i], &mut raw))
                {
                    unsafe { h3_send(true, i, raw.as_ptr(), raw.len()) };
                }
            }
        }
        for _ in 0..4 {
            let mut i = 0;
            let n = unsafe { h3_recv(false, &mut i, datagram.as_mut_ptr(), datagram.len()) };
            if n <= 0 {
                break;
            }
            if let Some(p) = peers.get_mut(i).and_then(|p| {
                p.control_at(
                    &datagram[..n as usize],
                    now,
                    (block.arrival != 0).then(|| {
                        block
                            .seq
                            .saturating_mul(2500)
                            .saturating_add(us().saturating_sub(block.arrival))
                    }),
                    random,
                )
            }) {
                unsafe { h3_send(false, i, p.as_ptr(), p.len()) };
            }
        }
        unsafe { h3_yield() };
    }
}
fn node_network(c: &Config) {
    let mut peer = NodePeer::new(&c.keys[0], random());
    let mut buf = [0; AUDIO_BYTES + 1];
    let mut block = Block::empty();
    loop {
        let now = us();
        if let Some(p) = peer.poll(now / 1000, random) {
            unsafe { h3_send(false, 0, p.as_ptr(), p.len()) };
        }
        for _ in 0..8 {
            let mut i = 0;
            let n = unsafe { h3_recv(true, &mut i, buf.as_mut_ptr(), buf.len()) };
            if n <= 0 {
                break;
            }
            let raw = &buf[..n as usize];
            if let Some((seq, bytes)) = peer.audio(raw, now / 1000) {
                for (frame, p) in block.pcm[0].iter_mut().zip(bytes.as_chunks::<4>().0.iter()) {
                    *frame = [
                        i16::from_le_bytes([p[0], p[1]]),
                        i16::from_le_bytes([p[2], p[3]]),
                    ];
                }
                block.seq = seq;
                block.arrival = now;
                block.clock_offset = peer.source_offset_us(now / 1000).unwrap_or(i64::MIN);
                unsafe { h3_enqueue(&block) };
            }
        }
        for _ in 0..2 {
            let mut i = 0;
            let n = unsafe { h3_recv(false, &mut i, buf.as_mut_ptr(), buf.len()) };
            if n <= 0 {
                break;
            }
            if peer.offer(&buf[..n as usize], now / 1000) {
                block.epoch = block.epoch.wrapping_add(1);
            } else {
                peer.timing(&buf[..n as usize], now / 1000);
            }
        }
        unsafe { h3_yield() };
    }
}
fn node_audio(c: &Config) -> bool {
    let mut jitter = JitterBuffer::new();
    let mut block = Block::empty();
    let mut epoch = 0;
    let mut output = [[0i32; 2]; FRAMES];
    loop {
        for _ in 0..8 {
            if !unsafe { h3_take(&mut block) } {
                break;
            }
            if epoch != block.epoch {
                jitter.reset();
                epoch = block.epoch;
            }
            // Xtensa is little-endian, PCM has no padding. Borrow until insert returns.
            let bytes =
                unsafe { core::slice::from_raw_parts(block.pcm[0].as_ptr().cast(), FRAMES * 4) };
            jitter.insert(block.seq, bytes, block.arrival);
        }
        jitter.prepare_at(
            FRAMES,
            (block.clock_offset != i64::MIN)
                .then(|| us().saturating_add_signed(block.clock_offset)),
        );
        for frame in &mut output {
            *frame = jitter
                .frame()
                .map(|x| (h3_audio::limit(x * c.gain_percent as f32 / 100.) * 2147483647.) as i32);
        }
        if !unsafe { h3_dac(output.as_ptr().cast()) } {
            return false;
        }
    }
}

/// # Safety
/// IDF passes its immutable, initialized h3_config for the lifetime of this task.
#[no_mangle]
pub unsafe extern "C" fn h3_audio_task(config: *const Config) -> bool {
    let c = unsafe { &*config };
    match (c.role, c.peers) {
        (1, 1..=2) => master_audio(c),
        (2, 1) => node_audio(c),
        _ => false,
    }
}
/// # Safety
/// Same lifetime as the audio task; the socket and queue must already be initialized.
#[no_mangle]
pub unsafe extern "C" fn h3_network_task(config: *const Config) {
    let c = unsafe { &*config };
    match (c.role, c.peers) {
        (1, 1..=2) => master_network(c),
        (2, 1) => node_network(c),
        _ => (),
    }
}

#[no_mangle]
pub extern "C" fn h3_self_test() -> bool {
    let mut routes = [Route::default(); 2];
    if compile_layout(&Speaker::rear_pair(), &mut routes).is_err() {
        return false;
    }
    let mut e = Extractor::new();
    let mut o = Output::new(routes[0]);
    let mut peak = 0.0f32;
    for i in 0..4096 {
        let x = if i % 41 < 21 { 0.6 } else { -0.6 };
        let scene = e.frame([x, -x], Mode::Adaptive, 1.);
        let v = o.frame(&scene, DEFAULT_GAIN, &mut []);
        peak = peak.max(v.abs());
        if !v.is_finite() || v.abs() > CEILING {
            return false;
        }
    }
    if peak < 0.001 || o.frame(&e.frame([f32::NAN, 0.], Mode::Adaptive, 1.), 1., &mut []) != 0. {
        return false;
    }
    // Ephemeral RAM-only fixture, no provisioned credential is used by the mock.
    let key = [19; 32];
    let mut m = MasterPeer::new(&key);
    let mut n = NodePeer::new(&key, [1; 16]);
    let hello = n.poll(0, || [2; 16]).unwrap();
    let offer = m.control(&hello, 0, || [3; 16]).unwrap();
    if !n.offer(&offer, 0) {
        return false;
    }
    m.control(&n.poll(0, || [4; 16]).unwrap(), 0, || [5; 16]);
    let mut raw = [0; AUDIO_BYTES];
    let mut j = JitterBuffer::new();
    for seq in 0..4 {
        m.session(1)
            .unwrap()
            .seal(seq, &[[4096; 2]; FRAMES], &mut raw);
        let Some((s, data)) = n.audio(&raw, 1) else {
            return false;
        };
        if !j.insert(s, data, seq * 2500) || n.audio(&raw, 1).is_some() {
            return false;
        }
    }
    j.prepare(FRAMES);
    (0..FRAMES).any(|_| j.frame()[0] > 0.001)
}
