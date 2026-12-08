use h3_audio::{Stereo, RATE};
pub const SEED: u32 = 0x5172_aa31;
pub struct Noise(pub u32);
impl Noise {
    pub fn next(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f64 / (u32::MAX as f64) * 2. - 1.) as f32
    }
}
pub struct Source {
    i: usize,
    noise: Noise,
}
impl Source {
    pub fn new() -> Self {
        Self {
            i: 0,
            noise: Noise(SEED),
        }
    }
    pub fn next(&mut self) -> Stereo {
        let phase = std::f32::consts::TAU * (self.i % RATE) as f32 / RATE as f32;
        self.i += 1;
        let center = 0.25 * (phase * 331.).sin();
        [
            center + 0.17 * (phase * 751.).sin() + 0.10 * self.noise.next(),
            center + 0.16 * (phase * 907.).sin() + 0.10 * self.noise.next(),
        ]
    }
}
