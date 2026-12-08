use crate::{limit, Fade, InvalidSetting, Scene, RATE};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bus {
    Direct,
    Ambient,
}

#[derive(Clone, Copy, Debug)]
pub struct Speaker {
    /// Metres relative to the listener. +x = right, +y = front, +z = up.
    pub xyz: [f32; 3],
    pub bus: Bus,
    pub trim: f32,
    pub delay_ms: f32,
}

impl Speaker {
    pub fn rear_pair() -> [Self; 2] {
        [-1., 1.].map(|x| Self {
            xyz: [x, -1., 0.],
            bus: Bus::Ambient,
            trim: 1.,
            delay_ms: 0.,
        })
    }
}

#[derive(Clone, Copy, Default)]
pub struct Route {
    gains: [f32; 2],
    direct: bool,
    pub delay_frames: usize,
}

/// DBAP, constant power per virtual source within its bus. Distance compensation
/// delays the nearer transducers by the difference in propagation time.
pub fn compile_layout(speakers: &[Speaker], routes: &mut [Route]) -> Result<(), InvalidSetting> {
    if speakers.is_empty() || speakers.len() != routes.len() {
        return Err(InvalidSetting);
    }
    let distance = |xyz: [f32; 3]| libm::sqrtf(xyz.iter().map(|v| v * v).sum());
    let mut far = 0.0_f32;
    for s in speakers {
        if !s.xyz.iter().all(|v| v.is_finite() && v.abs() <= 30.)
            || !(0.0..=2.0).contains(&s.trim)
            || !(0.0..=500.).contains(&s.delay_ms)
        {
            return Err(InvalidSetting);
        }
        far = far.max(distance(s.xyz));
    }
    let mut energy = [[0.0; 2]; 2];
    for (s, row) in speakers.iter().zip(routes.iter_mut()) {
        row.direct = s.bus == Bus::Direct;
        let bus = usize::from(row.direct);
        let y = if row.direct { 1. } else { -1. };
        for (i, x) in [-1., 1.].into_iter().enumerate() {
            let dx = s.xyz[0] - x;
            let dy = s.xyz[1] - y;
            let g = 1. / libm::sqrtf(dx * dx + dy * dy + s.xyz[2] * s.xyz[2] + 0.16);
            row.gains[i] = g;
            energy[bus][i] += g * g;
        }
        row.delay_frames =
            ((s.delay_ms * 0.001 + (far - distance(s.xyz)) / 343.) * RATE as f32 + 0.5) as usize;
    }
    for (s, row) in speakers.iter().zip(routes) {
        for (g, e) in row.gains.iter_mut().zip(energy[usize::from(row.direct)]) {
            *g *= s.trim / libm::sqrtf(e);
        }
    }
    Ok(())
}

pub struct Output {
    route: Route,
    pos: usize,
    valid: usize,
    fade: Fade,
}
impl Output {
    /// Caller provides exactly delay_frames samples of persistent storage at render time.
    pub fn new(route: Route) -> Self {
        Self {
            route,
            pos: 0,
            valid: 0,
            fade: Fade::default(),
        }
    }
    pub fn reset(&mut self) {
        self.valid = 0;
        self.pos = 0;
        self.fade = Fade::default();
    }
    pub fn frame(&mut self, scene: &Scene, gain: f32, delay: &mut [f32]) -> f32 {
        if !scene.valid || delay.len() != self.route.delay_frames || !(0.0..=1.0).contains(&gain) {
            self.reset();
            return 0.;
        }
        let pair = if self.route.direct {
            scene.direct
        } else {
            scene.ambient
        };
        let x = pair[0] * self.route.gains[0] + pair[1] * self.route.gains[1];
        if !x.is_finite() {
            self.reset();
            return 0.;
        }
        let mut sample = x;
        if !delay.is_empty() {
            sample = if self.valid == delay.len() {
                delay[self.pos]
            } else {
                self.valid += 1;
                0.
            };
            delay[self.pos] = x;
            self.pos += 1;
            if self.pos == delay.len() {
                self.pos = 0;
            }
        }
        limit(sample * self.fade.next(gain))
    }
}
