// Search recent render audio for sustained, delayed copies in the capture mix.
// A common musical tone can match waveform signs. Require its broadband energy
// envelope to match independently, at the same lag and on the same channel pair.
use h3_audio::Stereo;

#[derive(Clone, Copy, Default)]
struct Signature {
    wave: u64,
    energy: u64,
    level: f32,
}
#[derive(Default)]
struct Fingerprint {
    count: u32,
    sum: f32,
    power: f32,
    prev_sample: f32,
    prev_mean: f32,
    prev_power: f32,
    bits: Signature,
    level: f32,
    windows: u64,
}
impl Fingerprint {
    fn push(&mut self, x: f32) -> Option<Signature> {
        self.count += 1;
        self.sum += x;
        let diff = x - self.prev_sample;
        self.power += diff * diff;
        self.prev_sample = x;
        if self.count < 48 {
            return None;
        }
        let mean = self.sum / 48.;
        self.level += 0.05 * (mean.abs() - self.level);
        self.bits.wave = (self.bits.wave << 1) | u64::from(mean > self.prev_mean);
        self.bits.energy = (self.bits.energy << 1) | u64::from(self.power > self.prev_power);
        self.prev_mean = mean;
        self.prev_power = self.power;
        self.power = 0.;
        self.sum = 0.;
        self.count = 0;
        self.windows += 1;
        // A repeating tone is ambiguous at every multiple of its period.
        let periodic = (2..=20).any(|lag| {
            let changes = (self.bits.wave ^ (self.bits.wave >> lag)) & (u64::MAX >> lag);
            changes.count_ones() <= 2
        });
        if self.windows >= 64 && self.level > 0.00015 && !periodic {
            self.bits.level = self.level;
            Some(self.bits)
        } else {
            None
        }
    }
}

const HISTORY: usize = 768;
const CHANNELS: usize = 3;
type Entry = [Option<Signature>; CHANNELS];
pub struct Feedback {
    attenuated_only: bool,
    input: [Fingerprint; CHANNELS],
    output: [Fingerprint; CHANNELS],
    history: Box<[Entry]>,
    write: usize,
    matches: u8,
    previous_lag: usize,
    pair: usize,
}
impl Default for Feedback {
    fn default() -> Self {
        Self {
            attenuated_only: false,
            input: Default::default(),
            output: Default::default(),
            history: vec![[None; CHANNELS]; HISTORY].into_boxed_slice(),
            write: 0,
            matches: 0,
            previous_lag: 0,
            pair: 0,
        }
    }
}
fn observe(track: &mut [Fingerprint; CHANNELS], [l, r]: Stereo) -> Entry {
    let channels = [l, r, 0.5 * (l + r)];
    std::array::from_fn(|i| track[i].push(channels[i]))
}
impl Feedback {
    /// A direct output is the program itself. A same-level repeated phrase in
    /// the source is ambiguous, so require attenuation against its dry level.
    pub fn direct() -> Self {
        Self {
            attenuated_only: true,
            ..Self::default()
        }
    }
    pub fn sent(&mut self, frame: Stereo) {
        let entry = observe(&mut self.output, frame);
        if self.output[0].count == 0 {
            self.history[self.write] = entry;
            self.write = (self.write + 1) % HISTORY;
        }
    }
    pub fn captured(&mut self, frame: Stereo) -> bool {
        let input = observe(&mut self.input, frame);
        if self.input[0].count != 0 || !self.input[0].windows.is_multiple_of(64) {
            return false;
        }
        let mut best = None;
        for (i, query) in input.iter().enumerate() {
            let Some(query) = query else {
                continue;
            };
            for (idx, entry) in self.history.iter().enumerate() {
                for (j, reference) in entry.iter().enumerate() {
                    let Some(p) = reference else {
                        continue;
                    };
                    if self.attenuated_only && query.level > 0.68 * p.level {
                        continue;
                    }
                    let d = (query.wave ^ p.wave).count_ones();
                    let wave = d.min(64 - d);
                    if wave > 5 {
                        continue;
                    }
                    let energy = (query.energy ^ p.energy).count_ones();
                    if energy <= 9 && best.is_none_or(|(score, _, _)| wave + energy < score) {
                        best = Some((
                            wave + energy,
                            (self.write + HISTORY - 1 - idx) % HISTORY,
                            i * CHANNELS + j,
                        ));
                    }
                }
            }
        }
        if let Some((_, lag, pair)) = best {
            self.matches = if self.previous_lag.abs_diff(lag) <= 25 && self.pair == pair {
                self.matches.saturating_add(1)
            } else {
                1
            };
            self.previous_lag = lag;
            self.pair = pair;
        } else {
            self.matches = 0;
        }
        self.matches >= 3
    }
}
