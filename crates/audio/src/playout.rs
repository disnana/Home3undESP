use crate::{limit, Stereo, RATE};

#[derive(Default)]
pub struct Fade {
    gain: f32,
}
impl Fade {
    pub const fn new() -> Self {
        Self { gain: 0. }
    }
    /// Conceal short transport gaps within one millisecond.
    pub fn release_gap(&mut self) -> f32 {
        self.gain = (self.gain - 1. / 48.).max(0.);
        self.gain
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
        self.filtered += (error - self.filtered) * (dt / 1.2).min(1.);
        self.integral = (self.integral + 0.12 * self.filtered * dt).clamp(-1500., 1500.);
        self.ppm = (3. * self.filtered + self.integral).clamp(-2000., 2000.);
    }
    pub fn step(&self) -> f32 {
        1. + self.ppm * 1e-6
    }
}

/// Single-owner clock-domain bridge for capture and render on one audio worker.
pub struct ElasticBuffer<'a> {
    storage: &'a mut [Stereo],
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
impl<'a> ElasticBuffer<'a> {
    pub fn new(storage: &'a mut [Stereo]) -> Result<Self, crate::InvalidSetting> {
        if storage.len() < 4 {
            return Err(crate::InvalidSetting);
        }
        Ok(Self {
            storage,
            read: 0,
            len: 0,
            phase: 0.,
            primed: false,
            servo: ClockServo::default(),
            underruns: 0,
            overruns: 0,
            last: [0.; 2],
            ramp: Fade::default(),
        })
    }
    pub fn fill(&self) -> usize {
        self.len
    }
    /// Reclaim silence only if every sample through the landing frame is zero.
    /// Includes both channels and works when the candidate spans the ring end.
    pub fn shorten_silence_to(&mut self, keep: usize) -> usize {
        let skip = self.len.saturating_sub(keep.max(3));
        if skip == 0 {
            return 0;
        }
        let (head, tail) = self.storage.split_at(self.read);
        if tail
            .iter()
            .chain(head)
            .take(skip + 1)
            .any(|v| *v != [0.; 2])
        {
            return 0;
        }
        self.read = (self.read + skip) % self.storage.len();
        self.len -= skip;
        self.servo = ClockServo::default();
        skip
    }
    /// Drop stale queued frames after a stall. Blend the two read positions
    /// in-place so the output stays continuous across the skipped interval.
    pub fn shorten_to(&mut self, keep: usize) -> usize {
        let keep = keep.max(3);
        let skip = self.len.saturating_sub(keep);
        if skip == 0 {
            return 0;
        }
        let size = self.storage.len();
        let next = (self.read + skip) % size;
        let blend = skip.min(keep).min(96);
        for i in 0..blend {
            let old = self.storage[(self.read + i) % size];
            let new = &mut self.storage[(next + i) % size];
            let mix = i as f32 / blend as f32;
            for (to, from) in new.iter_mut().zip(old) {
                *to = from + mix * (*to - from);
            }
        }
        self.len -= skip;
        self.read = next;
        self.servo = ClockServo::default();
        skip
    }
    pub fn flush(&mut self) {
        self.len = 0;
        self.read = 0;
        self.phase = 0.;
        self.primed = false;
        self.servo = ClockServo::default();
    }
    pub fn push(&mut self, v: Stereo) {
        if self.len == self.storage.len() {
            self.overruns += 1;
            self.flush();
        }
        self.storage[(self.read + self.len) % self.storage.len()] = v;
        self.len += 1;
    }
    pub fn prepare(&mut self, target: usize, frames: usize) {
        if !self.primed && self.len >= target.max(frames.saturating_add(2)).max(3) {
            self.primed = true;
        }
        if self.primed {
            self.servo.update(self.len as f32 - target as f32, frames);
        }
    }
    pub fn frame(&mut self) -> Stereo {
        self.frame_with(|v| v)
    }
    /// Process the interpolated sample before the mandatory output limiter.
    /// Also clocks a downstream delay line when the source FIFO runs dry.
    pub fn frame_with(&mut self, process: impl FnOnce(Stereo) -> Stereo) -> Stereo {
        if self.primed && self.len < 3 {
            self.underruns += 1;
            self.flush();
        }
        if !self.primed {
            let gain = self.ramp.release_gap();
            return process(self.last.map(|x| x * gain)).map(limit);
        }
        let a = self.storage[self.read];
        let b = self.storage[(self.read + 1) % self.storage.len()];
        self.last = [
            a[0] + (b[0] - a[0]) * self.phase,
            a[1] + (b[1] - a[1]) * self.phase,
        ];
        self.phase += self.servo.step();
        let n = self.phase as usize;
        self.phase -= n as f32;
        self.read = (self.read + n) % self.storage.len();
        self.len -= n;
        let gain = self.ramp.next(1.);
        process(self.last.map(|x| x * gain)).map(limit)
    }
}
