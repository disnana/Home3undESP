use crate::settings::{MAX_FRONT_MS, MAX_REAR_DB};
use h3_audio::{limit, Fade, Stereo, RATE};

/// Delay taps share one stereo history at the 48 kHz playout rate, before SRC.
pub struct Front {
    history: Vec<Stereo>,
    write: usize,
    valid: usize,
    current: usize,
    next: usize,
    requested: usize,
    remaining: usize,
    gain: Fade,
}

const CROSSFADE: usize = RATE / 50;

impl Front {
    pub fn new(ms: u32) -> Self {
        let initial = Self::frames(ms);
        Self {
            history: vec![[0.; 2]; Self::frames(MAX_FRONT_MS) + 1],
            write: 0,
            valid: 0,
            current: initial,
            next: initial,
            requested: initial,
            remaining: 0,
            gain: Fade::new(),
        }
    }

    fn frames(ms: u32) -> usize {
        ms.min(MAX_FRONT_MS) as usize * (RATE / 1000)
    }

    pub fn reset(&mut self) {
        self.valid = 0;
        self.current = self.requested;
        self.next = self.requested;
        self.remaining = 0;
        self.gain = Fade::new();
    }

    pub fn set_delay(&mut self, ms: u32) {
        self.requested = Self::frames(ms);
    }

    fn tap(&self, delay: usize) -> Stereo {
        if delay >= self.valid {
            [0.; 2]
        } else {
            let i = if self.write >= delay {
                self.write - delay
            } else {
                self.history.len() - (delay - self.write)
            };
            self.history[i]
        }
    }

    pub fn frame(&mut self, input: Stereo, level: f32) -> Stereo {
        self.history[self.write] = input;
        self.valid = (self.valid + 1).min(self.history.len());
        if self.remaining == 0 && self.current != self.requested {
            self.next = self.requested;
            self.remaining = CROSSFADE;
        }
        let mut out = self.tap(self.current);
        if self.remaining > 0 {
            self.remaining -= 1;
            let mix = 1. - self.remaining as f32 / CROSSFADE as f32;
            for (v, new) in out.iter_mut().zip(self.tap(self.next)) {
                *v += mix * (new - *v);
            }
            if self.remaining == 0 {
                self.current = self.next;
            }
        }
        self.write += 1;
        if self.write == self.history.len() {
            self.write = 0;
        }
        let gain = self.gain.next(level);
        out.map(|x| limit(x * gain))
    }
}

/// Applied to the extracted ambience before speaker routing and its final limiter.
pub struct RearGain {
    db: u32,
    target: f32,
    gain: f32,
}

impl Default for RearGain {
    fn default() -> Self {
        Self {
            db: 0,
            target: 1.,
            gain: 1.,
        }
    }
}

impl RearGain {
    pub fn set_db(&mut self, db: u32) {
        let db = db.min(MAX_REAR_DB);
        if self.db != db {
            self.db = db;
            self.target = 10_f32.powf(db as f32 / 20.);
        }
    }

    pub fn apply(&mut self, ambient: Stereo) -> Stereo {
        self.gain += (self.target - self.gain).clamp(-1. / 480., 1. / 480.);
        ambient.map(|x| x * self.gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_capture_plays_out_the_delayed_stereo_tail_through_the_output_clock() {
        let mut storage = [[0.; 2]; 1201];
        let mut fifo = h3_audio::ElasticBuffer::new(&mut storage).unwrap();
        for i in 0..1200 {
            fifo.push(if i == 1000 { [1., -0.9] } else { [0.; 2] });
        }
        let mut direct = Front::new(120);
        fifo.prepare(1200, 120);
        let at = 1000 + 120 * (RATE / 1000);
        for i in 0..at + 32 {
            let frame = fifo.frame_with(|pair| direct.frame(pair, 0.25));
            if i == at {
                assert_eq!(frame, [0.25, -0.225]);
            } else {
                assert_eq!(frame, [0.; 2]);
            }
        }
        assert_eq!(fifo.underruns, 1);
    }

    #[test]
    fn delay_keeps_channels_and_wraps_at_its_maximum_then_discards_history_on_reset() {
        let mut f = Front::new(MAX_FRONT_MS);
        let n = Front::frames(MAX_FRONT_MS);
        for i in 0..3 * n {
            let v = if i == n - 1 { [0.4, -0.14] } else { [0.; 2] };
            let expected = if i == 2 * n - 1 {
                [0.4, -0.14]
            } else {
                [0.; 2]
            };
            assert_eq!(f.frame(v, 1.), expected);
        }
        f.frame([0.2; 2], 1.);
        f.reset();
        for _ in 0..=n {
            assert_eq!(f.frame([0.; 2], 1.), [0.; 2]);
        }
    }

    #[test]
    fn live_delay_blends_taps_and_follows_the_last_slider_request() {
        let mut f = Front::new(0);
        for _ in 0..RATE / 2 {
            f.frame([0.4; 2], 1.);
        }
        f.set_delay(300);
        for i in 0..CROSSFADE * 3 {
            if i == 100 {
                f.set_delay(20);
            }
            let y = f.frame([-0.4; 2], 1.)[0];
            if i < CROSSFADE {
                assert!((y - (-0.4 + 0.8 * (i + 1) as f32 / CROSSFADE as f32)).abs() < 1e-5);
            }
        }
        assert_eq!(f.current, 960);
        assert_eq!(f.remaining, 0);
        for _ in 0..960 {
            assert_eq!(f.frame([0.3, -0.2], 1.), [-0.4; 2]);
        }
        assert_eq!(f.frame([0.; 2], 1.), [0.3, -0.2]);
    }

    #[test]
    fn rear_boost_ramps_to_six_decibels_and_preserves_silence() {
        let mut g = RearGain::default();
        g.set_db(6);
        assert!(g.apply([0.1; 2])[0] < 0.101);
        for _ in 0..1000 {
            g.apply([0.; 2]);
        }
        let out = g.apply([0.1, -0.1]);
        assert!((out[0] - 0.199526).abs() < 1e-5 && out[1] == -out[0]);
        assert_eq!(g.apply([0.; 2]), [0.; 2]);
    }
}
