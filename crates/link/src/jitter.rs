use crate::{Pcm, FRAMES};
use h3_audio::{limit, ClockServo, Fade, Stereo};

pub const SLOTS: usize = 16;
#[derive(Clone, Copy)]
struct Slot {
    seq: Option<u64>,
    pcm: Pcm,
}

/// Fixed memory, one owner. Arrival time uses local monotonic microseconds.
pub struct JitterBuffer {
    slots: [Slot; SLOTS],
    cursor: Option<u64>,
    high: u64,
    played_before: u64,
    offset: usize,
    phase: f32,
    playing: bool,
    last_arrival: Option<(u64, u64)>,
    jitter_us: f32,
    target: usize,
    servo: ClockServo,
    fade: Fade,
    last: Stereo,
    pub lost: u64,
    pub late: u64,
    pub resyncs: u64,
}
impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}
impl JitterBuffer {
    pub const fn new() -> Self {
        Self {
            slots: [Slot {
                seq: None,
                pcm: [[0; 2]; FRAMES],
            }; SLOTS],
            cursor: None,
            high: 0,
            played_before: 0,
            offset: 0,
            phase: 0.,
            playing: false,
            last_arrival: None,
            jitter_us: 0.,
            target: 3,
            servo: ClockServo::new(),
            fade: Fade::new(),
            last: [0.; 2],
            lost: 0,
            late: 0,
            resyncs: 0,
        }
    }
    pub fn reset(&mut self) {
        for s in &mut self.slots {
            s.seq = None;
        }
        self.cursor = None;
        self.offset = 0;
        self.phase = 0.;
        self.playing = false;
        self.high = 0;
        self.played_before = 0;
        self.last_arrival = None;
        self.jitter_us = 0.;
        self.target = 3;
        self.servo = ClockServo::default();
        self.fade = Fade::default();
        self.last = [0.; 2];
    }
    pub fn span_frames(&self) -> usize {
        self.cursor
            .filter(|n| *n <= self.high)
            .map_or(0, |n| ((self.high - n + 1) as usize) * FRAMES - self.offset)
    }
    pub fn target_frames(&self) -> usize {
        self.target * FRAMES
    }
    pub fn correction_ppm(&self) -> f32 {
        self.servo.ppm
    }

    /// Payload must already be authenticated by NodePeer.
    pub fn insert(&mut self, seq: u64, bytes: &[u8], us: u64) -> bool {
        if bytes.len() != FRAMES * 4 || seq > u64::MAX / FRAMES as u64 {
            return false;
        }
        if seq < self.played_before {
            self.late += 1;
            return false;
        }
        if let Some(n) = self.cursor {
            if seq < n && (self.playing || self.high.saturating_sub(seq) >= SLOTS as u64) {
                self.late += 1;
                return false;
            }
            if seq.saturating_sub(n) >= SLOTS as u64 {
                self.reset();
                self.resyncs += 1;
            }
        }
        let slot = &mut self.slots[seq as usize % SLOTS];
        if slot.seq == Some(seq) {
            return false;
        }
        self.cursor = Some(self.cursor.map_or(seq, |c| c.min(seq)));
        self.high = self.high.max(seq);
        if self.last_arrival.is_none_or(|(s, _)| seq > s) {
            if let Some((s, t)) = self.last_arrival {
                let delta = us.saturating_sub(t) as f32 - (seq - s) as f32 * 2500.;
                self.jitter_us += (delta.abs() - self.jitter_us) / 16.;
                self.target = (3 + (4. * self.jitter_us / 2500.) as usize).min(SLOTS - 3);
            }
            self.last_arrival = Some((seq, us));
        }
        slot.seq = Some(seq);
        for (p, f) in bytes.as_chunks::<4>().0.iter().zip(&mut slot.pcm) {
            *f = [
                i16::from_le_bytes([p[0], p[1]]),
                i16::from_le_bytes([p[2], p[3]]),
            ];
        }
        true
    }
    pub fn prepare(&mut self, frames: usize) {
        let span = self.span_frames();
        if !self.playing && span >= self.target_frames() {
            self.playing = true;
        }
        if self.playing {
            self.servo
                .update(span as f32 - self.target_frames() as f32, frames);
        }
    }
    pub fn next_sample(&self) -> Option<u64> {
        self.cursor.map(|n| {
            n.saturating_mul(FRAMES as u64)
                .saturating_add(self.offset as u64)
        })
    }
    /// Local playout follows a common 20 ms presentation deadline where a clock
    /// estimate is available. Very jittery links can request additional headroom.
    pub fn prepare_at(&mut self, frames: usize, source_us: Option<u64>) {
        let Some(now) = source_us else {
            self.prepare(frames);
            return;
        };
        let Some(mut seq) = self.cursor else {
            return;
        };
        let target = self.target.max(8) as u64 * 2500;
        let mut age = now.saturating_sub(
            seq.saturating_mul(2500)
                .saturating_add(self.offset as u64 * 1_000_000 / 48_000),
        );
        // Discard obsolete complete blocks after a stall or a new clock anchor.
        while age > target + 7500 && seq < self.high {
            self.slots[seq as usize % SLOTS].seq = None;
            seq += 1;
            self.cursor = Some(seq);
            self.played_before = seq;
            self.offset = 0;
            self.phase = 0.;
            self.playing = false;
            self.resyncs += 1;
            age = now.saturating_sub(seq.saturating_mul(2500));
        }
        if age.saturating_add(5000) < target {
            self.playing = false;
        }
        if !self.playing && age >= target && self.span_frames() >= self.target_frames() {
            self.playing = true;
            self.servo = ClockServo::default();
        }
        if self.playing {
            let error = (age.min(100000) as f32 - target as f32) * 0.048;
            self.servo.update(error, frames);
        }
    }
    fn at(&self, seq: u64, idx: usize) -> Option<Stereo> {
        let slot = &self.slots[seq as usize % SLOTS];
        (slot.seq == Some(seq)).then(|| slot.pcm[idx].map(|x| x as f32 / 32768.))
    }
    pub fn frame(&mut self) -> Stereo {
        let Some(seq) = self.cursor.filter(|_| self.playing) else {
            let gain = self.fade.release_gap();
            return self.last.map(|x| limit(x * gain));
        };
        let current = self.at(seq, self.offset);
        let gain = if let Some(a) = current {
            let next = self.offset + 1;
            let b = self
                .at(seq + (next / FRAMES) as u64, next % FRAMES)
                .unwrap_or(a);
            self.last = [
                a[0] + (b[0] - a[0]) * self.phase,
                a[1] + (b[1] - a[1]) * self.phase,
            ];
            self.fade.next(1.)
        } else {
            self.fade.release_gap()
        };
        self.phase += self.servo.step();
        let n = self.phase as usize;
        self.phase -= n as f32;
        self.offset += n;
        if self.offset >= FRAMES {
            if current.is_none() {
                self.lost += 1;
            }
            self.slots[seq as usize % SLOTS].seq = None;
            self.played_before = seq + 1;
            self.cursor = Some(seq + 1);
            self.offset -= FRAMES;
            if seq >= self.high {
                self.playing = false;
                self.cursor = None;
                self.offset = 0;
                self.phase = 0.;
                self.servo = ClockServo::default();
            }
        }
        self.last.map(|x| limit(x * gain))
    }
}
