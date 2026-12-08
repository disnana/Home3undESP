// Compare coarse sign fingerprints. Two independent streams may have different
// callback sizes, gain, polarity and clock phase. Matching is only a stop signal.
#[derive(Default)]
struct Fingerprint {
    n: u32,
    sum: f32,
    prev: f32,
    bits: u64,
    level: f32,
    samples: u64,
}
impl Fingerprint {
    fn push(&mut self, x: f32) -> Option<u64> {
        self.n += 1;
        self.sum += x;
        if self.n < 48 {
            return None;
        }
        let v = self.sum / 48.;
        self.sum = 0.;
        self.n = 0;
        self.samples += 1;
        self.level += 0.05 * (v.abs() - self.level);
        self.bits = (self.bits << 1) | u64::from(v > self.prev);
        self.prev = v;
        if self.samples >= 64
            && self.level > 0.00015
            && (12..=52).contains(&(self.bits ^ (self.bits >> 1)).count_ones())
        {
            Some(self.bits)
        } else {
            None
        }
    }
}
pub struct Feedback {
    input: Fingerprint,
    output: Fingerprint,
    history: [Option<u64>; 768],
    write: usize,
    matches: u8,
    previous_lag: usize,
}
impl Default for Feedback {
    fn default() -> Self {
        Self {
            input: Fingerprint::default(),
            output: Fingerprint::default(),
            history: [None; 768],
            write: 0,
            matches: 0,
            previous_lag: 0,
        }
    }
}
impl Feedback {
    pub fn sent(&mut self, frame: [f32; 2]) {
        let bits = self.output.push(frame[0]);
        if self.output.n == 0 {
            self.history[self.write] = bits;
            self.write = (self.write + 1) % self.history.len();
        }
    }
    pub fn captured(&mut self, frame: [f32; 2]) -> bool {
        let bits = self.input.push(frame[0]);
        if self.input.n != 0 || !self.input.samples.is_multiple_of(64) {
            return false;
        }
        let Some(bits) = bits else {
            self.matches = 0;
            return false;
        };
        let mut best = (u32::MAX, 0);
        for (idx, p) in self.history.iter().enumerate() {
            if let Some(p) = p {
                let d = (bits ^ p).count_ones();
                let d = d.min(64 - d);
                if d < best.0 {
                    best = (
                        d,
                        (self.write + self.history.len() - 1 - idx) % self.history.len(),
                    );
                }
            }
        }
        if best.0 <= 5 {
            self.matches = if best.1.abs_diff(self.previous_lag) <= 25 {
                self.matches + 1
            } else {
                1
            };
            self.previous_lag = best.1;
        } else {
            self.matches = 0;
        }
        self.matches >= 3
    }
}
