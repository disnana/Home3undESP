use crate::{limit, Stereo, RATE};

#[derive(Default)]
pub struct Fade {
    gain: f32,
}
impl Fade {
    pub const fn new() -> Self {
        Self { gain: 0. }
    }
    pub fn next(&mut self, target: f32) -> f32 {
        if !(0.0..=1.).contains(&target) {
            self.gain = 0.;
            return 0.;
        }
        self.gain += (target - self.gain).clamp(-1. / 480., 1. / 480.);
        self.gain
    }
}

/// PI controller operating on the error in buffered frames. Call once per output block.
#[derive(Default)]
pub struct ClockServo {
    filtered: f32,
    integral: f32,
    pub ppm: f32,
}
impl ClockServo {
    pub const fn new() -> Self {
        Self {
            filtered: 0.,
            integral: 0.,
            ppm: 0.,
        }
    }
    pub fn update(&mut self, error: f32, frames: usize) {
        let dt = frames as f32 / RATE as f32;
        self.filtered += (error - self.filtered) * (dt / 0.35).min(1.);
        self.integral = (self.integral + 0.8 * self.filtered * dt).clamp(-1500., 1500.);
        self.ppm = (6. * self.filtered + self.integral).clamp(-2000., 2000.);
    }
    pub fn step(&self) -> f32 {
        1. + self.ppm * 1e-6
    }
}

/// Single-owner clock-domain bridge for capture and render on one audio worker.
#[derive(Default)]
pub struct ElasticBuffer {
    read: usize,
    len: usize,
    phase: f32,
    primed: bool,
    pub servo: ClockServo,
    pub underruns: u64,
    pub overruns: u64,
    last: Stereo,
    ramp: Fade,
}
impl ElasticBuffer {
    pub fn fill(&self) -> usize {
        self.len
    }
    pub fn flush(&mut self) {
        self.len = 0;
        self.read = 0;
        self.phase = 0.;
        self.primed = false;
        self.servo = ClockServo::default();
    }
    pub fn push(&mut self, storage: &mut [Stereo], v: Stereo) {
        if storage.len() < 4 {
            return;
        }
        if self.len == storage.len() {
            self.overruns += 1;
            self.flush();
        }
        storage[(self.read + self.len) % storage.len()] = v;
        self.len += 1;
    }
    pub fn prepare(&mut self, target: usize, frames: usize) {
        if !self.primed && self.len >= target.max(3) {
            self.primed = true;
        }
        if self.primed {
            self.servo.update(self.len as f32 - target as f32, frames);
        }
    }
    pub fn next(&mut self, storage: &[Stereo]) -> Stereo {
        if self.primed && self.len < 3 {
            self.underruns += 1;
            self.flush();
        }
        if !self.primed {
            let gain = self.ramp.next(0.);
            return self.last.map(|x| limit(x * gain));
        }
        let a = storage[self.read];
        let b = storage[(self.read + 1) % storage.len()];
        self.last = [
            a[0] + (b[0] - a[0]) * self.phase,
            a[1] + (b[1] - a[1]) * self.phase,
        ];
        self.phase += self.servo.step();
        let n = self.phase as usize;
        self.phase -= n as f32;
        self.read = (self.read + n) % storage.len();
        self.len -= n;
        let gain = self.ramp.next(1.);
        self.last.map(|x| limit(x * gain))
    }
}
