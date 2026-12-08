use crate::Stereo;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Off,
    MidSide,
    #[default]
    Adaptive,
}

#[derive(Clone, Copy, Default)]
pub struct Scene {
    pub direct: Stereo,
    pub ambient: Stereo,
    /// False invalidates pending delay samples at every output.
    pub valid: bool,
}

#[derive(Clone, Copy, Default)]
struct Band {
    power: [f32; 3],
    sums: [f32; 3],
    shared: f32,
    diffuse: f32,
    transient: f32,
}

impl Band {
    fn process(&mut self, [l, r]: Stereo, update: bool) -> Stereo {
        self.sums[0] += l * l;
        self.sums[1] += r * r;
        self.sums[2] += l * r;
        if update {
            let old_energy = self.power[0] + self.power[1];
            // One update per 32 frames. Exponential power average ~13 ms.
            for (p, s) in self.power.iter_mut().zip(&mut self.sums) {
                *p += 0.05 * (*s - *p);
                if p.abs() < 1e-30 {
                    *p = 0.;
                }
                *s = 0.0;
            }
            let [ll, rr, lr] = self.power;
            let sum = ll + rr;
            let geom = libm::sqrtf(ll * rr);
            let rho = (lr / (geom + 1e-12)).clamp(0.0, 1.0);
            let balance = 2.0 * geom / (sum + 1e-12);
            // Positive coherence suppresses a panned primary as well as centered speech.
            self.shared = rho;
            self.diffuse = balance * (1.0 - rho);
            self.transient = (old_energy / (sum + 1e-12)).clamp(0.2, 1.0);
        }
        let gain = self.diffuse * self.transient;
        let common = (l + r) * 0.5 * self.shared;
        [(l - common) * gain, (r - common) * gain]
    }
}

// First-order all-pass with a short delay. Each channel uses a distinct period.
#[derive(Clone)]
struct AllPass<const N: usize> {
    delay: [f32; N],
    index: usize,
}
impl<const N: usize> AllPass<N> {
    const fn new() -> Self {
        Self {
            delay: [0.; N],
            index: 0,
        }
    }
    fn tick(&mut self, x: f32, a: f32) -> f32 {
        let y = self.delay[self.index] - a * x;
        let state = x + a * y;
        self.delay[self.index] = if state.abs() < 1e-20 { 0. } else { state };
        self.index += 1;
        if self.index == N {
            self.index = 0;
        }
        y
    }
}

pub struct Extractor {
    low: Stereo,
    bands: [Band; 2],
    phase: u8,
    left: AllPass<37>,
    right: AllPass<59>,
    adaptive_mix: f32,
    effect: f32,
}

impl Default for Extractor {
    fn default() -> Self {
        Self::new()
    }
}
impl Extractor {
    pub const fn new() -> Self {
        const BAND: Band = Band {
            power: [0.; 3],
            sums: [0.; 3],
            shared: 0.,
            diffuse: 0.,
            transient: 0.,
        };
        Self {
            low: [0.; 2],
            bands: [BAND; 2],
            phase: 0,
            left: AllPass::new(),
            right: AllPass::new(),
            adaptive_mix: 1.,
            effect: 0.,
        }
    }

    /// 48 kHz. Switching mode and effect is smoothed across sample boundaries.
    pub fn frame(&mut self, input: Stereo, mode: Mode, amount: f32) -> Scene {
        if !input.iter().all(|x| x.is_finite() && x.abs() <= 16.) || !(0.0..=1.0).contains(&amount)
        {
            *self = Self::new();
            return Scene::default();
        }
        let target = if mode == Mode::Adaptive { 1. } else { 0. };
        let was_adaptive = self.adaptive_mix > 0.;
        self.adaptive_mix = slew(self.adaptive_mix, target);
        let mut ambient = [0.; 2];
        if self.adaptive_mix > 0. {
            self.phase = (self.phase + 1) & 31;
            let mut high = [0.; 2];
            for c in 0..2 {
                self.low[c] += 0.08756 * (input[c] - self.low[c]);
                if self.low[c].abs() < 1e-20 {
                    self.low[c] = 0.;
                }
                high[c] = input[c] - self.low[c];
            }
            let bass = self.bands[0].process(self.low, self.phase == 0);
            let treble = self.bands[1].process(high, self.phase == 0);
            ambient = [0.45 * bass[0] + treble[0], 0.45 * bass[1] + treble[1]];
        } else if was_adaptive {
            self.low = [0.; 2];
            self.bands = [Band::default(); 2];
            self.phase = 0;
        }
        let side = (input[0] - input[1]) * 0.5;
        self.effect = slew(self.effect, if mode == Mode::Off { 0. } else { amount });
        let mixed = |c: usize, s: f32| s + self.adaptive_mix * (ambient[c] - s);
        let l = self.left.tick(mixed(0, side), 0.52);
        let r = self.right.tick(mixed(1, -side), -0.43);
        Scene {
            direct: input,
            ambient: [l * self.effect, r * self.effect],
            valid: true,
        }
    }
}

#[inline]
fn slew(value: f32, target: f32) -> f32 {
    value + (target - value).clamp(-1. / 480., 1. / 480.)
}
