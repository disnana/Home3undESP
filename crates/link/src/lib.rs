#![no_std]
#![forbid(unsafe_code)]

mod jitter;
mod session;
pub use jitter::{JitterBuffer, SLOTS};
pub use session::{Control, MasterPeer, NodePeer, Nonce, CONTROL_BYTES};

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const FRAMES: usize = 120;
const HEADER: usize = 28;
pub const AUDIO_BYTES: usize = HEADER + FRAMES * 4 + 16;
pub type Pcm = [[i16; 2]; FRAMES];
pub type Key = [u8; 32];
type Mac256 = Hmac<Sha256>;

fn keyed(key: &Key) -> Mac256 {
    Mac256::new_from_slice(key).expect("HMAC accepts a 32-byte key")
}
fn sign(mac: &Mac256, data: &[u8]) -> Key {
    let mut m = mac.clone();
    m.update(data);
    m.finalize().into_bytes().into()
}
fn authentic(mac: &Mac256, data: &[u8], tag: &[u8]) -> bool {
    let mut m = mac.clone();
    m.update(data);
    m.verify_truncated_left(tag).is_ok()
}

#[derive(Clone)]
pub struct Session {
    auth: Mac256,
    id: [u8; 8],
}
impl Session {
    fn derive(root: &Mac256, client: Nonce, server: Nonce) -> Self {
        let mut k = root.clone();
        k.update(b"H3/v1/audio");
        k.update(&client);
        k.update(&server);
        let key = k.finalize().into_bytes().into();
        let auth = keyed(&key);
        let id = sign(&auth, b"H3/v1/session")[..8].try_into().unwrap();
        Self { auth, id }
    }
    /// Sequence counts source blocks since master boot, including dropped blocks.
    pub fn seal(&self, seq: u64, pcm: &Pcm, out: &mut [u8; AUDIO_BYTES]) -> bool {
        let Some(ts) = seq.checked_mul(FRAMES as u64) else {
            return false;
        };
        out[..4].copy_from_slice(b"H3\x01D");
        out[4..12].copy_from_slice(&self.id);
        out[12..20].copy_from_slice(&seq.to_le_bytes());
        out[20..28].copy_from_slice(&ts.to_le_bytes());
        let (body, tag) = out.split_at_mut(AUDIO_BYTES - 16);
        for (p, f) in body[HEADER..].as_chunks_mut::<4>().0.iter_mut().zip(pcm) {
            p[..2].copy_from_slice(&f[0].to_le_bytes());
            p[2..].copy_from_slice(&f[1].to_le_bytes());
        }
        tag.copy_from_slice(&sign(&self.auth, body)[..16]);
        true
    }
    fn open<'a>(&self, raw: &'a [u8], replay: &mut Replay) -> Option<(u64, &'a [u8])> {
        if raw.len() != AUDIO_BYTES || &raw[..4] != b"H3\x01D" || raw[4..12] != self.id {
            return None;
        }
        let seq = u64::from_le_bytes(raw[12..20].try_into().ok()?);
        let ts = u64::from_le_bytes(raw[20..28].try_into().ok()?);
        let (body, tag) = raw.split_at(AUDIO_BYTES - 16);
        if seq.checked_mul(FRAMES as u64) != Some(ts)
            || !replay.new_value(seq)
            || !authentic(&self.auth, body, tag)
        {
            return None;
        }
        replay.record(seq);
        Some((seq, &body[HEADER..]))
    }
}

#[derive(Default)]
struct Replay {
    high: u64,
    mask: u64,
}
impl Replay {
    fn new_value(&self, n: u64) -> bool {
        if n > self.high {
            return true;
        }
        let back = self.high - n;
        back < 64 && self.mask & (1 << back) == 0
    }
    fn record(&mut self, n: u64) {
        if n > self.high {
            self.mask = self
                .mask
                .checked_shl((n - self.high).min(64) as u32)
                .unwrap_or(0);
            self.high = n;
        }
        self.mask |= 1 << (self.high - n);
    }
}
