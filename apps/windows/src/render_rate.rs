//! Render-only, fixed-ratio converter for 44.1 kHz stereo Bluetooth mix formats.
//! The feedback reference, DSP, and asynchronous clock servo stay at 48 kHz.
use h3_audio::Stereo;

const PHASES: usize = 147;
const TAPS: usize = 64;

pub struct To44100 {
    kernels: Vec<[f32; TAPS]>,
    history: [Stereo; TAPS * 2],
    oldest: usize,
    phase: usize,
    advance: usize,
}

impl To44100 {
    pub fn new() -> Self {
        use std::f64::consts::PI;
        // Windowed sinc, 20.5 kHz cutoff. Coefficients are built once at open.
        let cutoff = 20500. / 24000.;
        let kernels = (0..PHASES)
            .map(|phase| {
                let mut taps = std::array::from_fn(|j| {
                    let x = j as f64 - (TAPS / 2 - 1) as f64 - phase as f64 / PHASES as f64;
                    let a = 2. * PI * j as f64 / (TAPS - 1) as f64;
                    let window = 0.42 - 0.5 * a.cos() + 0.08 * (2. * a).cos();
                    let sinc = if x == 0. {
                        cutoff
                    } else {
                        (PI * cutoff * x).sin() / (PI * x)
                    };
                    (window * sinc) as f32
                });
                let sum: f32 = taps.iter().sum();
                for tap in &mut taps {
                    *tap /= sum;
                }
                taps
            })
            .collect();
        Self {
            kernels,
            history: [[0.; 2]; TAPS * 2],
            oldest: 0,
            phase: 0,
            advance: 1,
        }
    }
    pub fn reset(&mut self) {
        self.history.fill([0.; 2]);
        self.oldest = 0;
        self.phase = 0;
        self.advance = 1;
    }
    #[inline]
    pub fn frame(&mut self, mut source: impl FnMut() -> Stereo) -> Stereo {
        for _ in 0..self.advance {
            let v = source();
            self.history[self.oldest] = v;
            self.history[self.oldest + TAPS] = v;
            self.oldest = (self.oldest + 1) % TAPS;
        }
        let mut out = [0.; 2];
        for (&tap, &v) in self.kernels[self.phase]
            .iter()
            .zip(&self.history[self.oldest..self.oldest + TAPS])
        {
            out[0] += tap * v[0];
            out[1] += tap * v[1];
        }
        self.phase += 160;
        self.advance = self.phase / PHASES;
        self.phase %= PHASES;
        out
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rational_rate_preserves_stereo_and_rejects_aliases() {
        let mut r = To44100::new();
        for (hz, expected) in [(1000., 1.), (18000., 1.), (23500., 0.)] {
            r.reset();
            let mut n = 0i32;
            let mut power = 0.;
            for i in 0..44100 {
                let y = r.frame(|| {
                    let x = (n as f64 * std::f64::consts::TAU * hz / 48000.).sin() as f32;
                    n += 1;
                    [x, -x]
                });
                assert!((y[0] + y[1]).abs() < 1e-6);
                if i >= 1000 {
                    power += f64::from(y[0]).powi(2);
                }
            }
            assert!((n - 48000).abs() <= 1);
            let amplitude = (power * 2. / 43100.).sqrt();
            assert!((amplitude - expected).abs() < 0.01, "{hz} Hz: {amplitude}");
        }
    }
}
