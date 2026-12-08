use h3_audio::{compile_layout, Bus, Route, Speaker, DEFAULT_GAIN};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputProfile {
    #[default]
    Standard,
    Bluetooth,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub azimuth: f32,
    pub distance: f32,
    pub trim: f32,
    pub delay_ms: f32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preset {
    pub capture: String,
    pub output: String,
    // Legacy files retain the buffering used when they were saved.
    #[serde(default)]
    pub output_profile: OutputProfile,
    pub mode: usize,
    pub level: u32,
    pub effect: u32,
    pub channels: [Channel; 2],
}
impl Default for Preset {
    fn default() -> Self {
        Self {
            capture: String::new(),
            output: String::new(),
            output_profile: OutputProfile::Bluetooth,
            mode: 2,
            level: (DEFAULT_GAIN * 100.) as u32,
            effect: 65,
            channels: [-135., 135.].map(|azimuth| Channel {
                azimuth,
                distance: 1.4,
                trim: 1.,
                delay_ms: 0.,
            }),
        }
    }
}
impl Preset {
    pub fn routes(&self) -> Result<[Route; 2], String> {
        if self.mode > 2 || self.level > 100 || self.effect > 100 {
            return Err("音量・効果の範囲が不正です".into());
        }
        let mut speakers = Speaker::rear_pair();
        for (c, s) in self.channels.iter().zip(&mut speakers) {
            if !(-180.0..=180.).contains(&c.azimuth) || !(0.1..=30.).contains(&c.distance) {
                return Err("角度は ±180°、距離は 0.1–30 m です".into());
            }
            let angle = c.azimuth.to_radians();
            *s = Speaker {
                xyz: [c.distance * angle.sin(), c.distance * angle.cos(), 0.],
                bus: Bus::Ambient,
                trim: c.trim,
                delay_ms: c.delay_ms,
            };
        }
        let mut routes = [Route::default(); 2];
        compile_layout(&speakers, &mut routes)
            .map_err(|_| "トリムは 0–2、遅延は 0–500 ms です".to_string())?;
        Ok(routes)
    }
}
#[derive(Clone, Default, Debug)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub container: Option<String>,
}
pub fn check_route(a: &Endpoint, b: &Endpoint, defaults: &[String]) -> Result<(), String> {
    if a.id.is_empty() || b.id.is_empty() || a.id.eq_ignore_ascii_case(&b.id) {
        return Err("異なる再生端点を選んでください".into());
    }
    if a.container.is_some() && a.container == b.container {
        return Err("両端点が同じデバイスに属しています".into());
    }
    if defaults.iter().any(|id| id.eq_ignore_ascii_case(&b.id)) {
        return Err("後方出力が Windows の既定再生端点です".into());
    }
    Ok(())
}
