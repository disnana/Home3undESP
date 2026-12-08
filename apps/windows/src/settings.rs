use h3_audio::{compile_layout, Bus, Route, Speaker, DEFAULT_GAIN};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputProfile {
    #[default]
    Standard,
    Bluetooth,
    BluetoothStable,
}
impl OutputProfile {
    pub fn period_ms(self) -> Option<u32> {
        match self {
            Self::Standard => None,
            Self::Bluetooth => Some(4),
            Self::BluetoothStable => Some(8),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Routing {
    #[default]
    RearOnly,
    FrontAndRear,
}

pub const MAX_FRONT_MS: u32 = 500;
pub const MAX_REAR_DB: u32 = 12;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub azimuth: f32,
    pub distance: f32,
    pub trim: f32,
    pub delay_ms: f32,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preset {
    pub capture: String,
    pub output: String,
    pub routing: Routing,
    pub front_output: String,
    pub front_delay_ms: u32,
    pub front_level: u32,
    pub rear_boost_db: u32,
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
            routing: Routing::RearOnly,
            front_output: String::new(),
            front_delay_ms: 0,
            front_level: 25,
            rear_boost_db: 0,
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
        if self.mode > 2
            || self.level > 100
            || self.effect > 100
            || self.front_level > 100
            || self.front_delay_ms > MAX_FRONT_MS
            || self.rear_boost_db > MAX_REAR_DB
        {
            return Err("音量・効果・前方遅延の範囲が不正です".into());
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
impl Endpoint {
    pub fn label(&self, devices: &[Self]) -> String {
        let mut peers = devices
            .iter()
            .filter(|d| d.id != self.id && d.name == self.name)
            .peekable();
        if peers.peek().is_none() {
            return self.name.clone();
        }
        // Paired devices of the same model often share a friendly name. Show
        // part of the opaque endpoint ID, which survives list reordering.
        fn suffix(id: &str) -> &str {
            let id = id.trim_end_matches('}');
            let start = id.char_indices().rev().nth(7).map_or(0, |(i, _)| i);
            &id[start..]
        }
        let short = suffix(&self.id);
        let tag = if peers.any(|d| suffix(&d.id) == short) {
            &self.id
        } else {
            short
        };
        format!("[{tag}] {}", self.name)
    }
}
fn distinct(a: &Endpoint, b: &Endpoint) -> Result<(), String> {
    if a.id.is_empty() || b.id.is_empty() || a.id.eq_ignore_ascii_case(&b.id) {
        return Err("異なる再生端点を選んでください".into());
    }
    if a.container
        .as_ref()
        .zip(b.container.as_ref())
        .is_some_and(|(x, y)| x.eq_ignore_ascii_case(y))
    {
        return Err("両端点が同じデバイスに属しています".into());
    }
    Ok(())
}

pub fn check_route(
    source: &Endpoint,
    rear: &Endpoint,
    front: Option<&Endpoint>,
    defaults: &[String],
) -> Result<(), String> {
    distinct(source, rear)?;
    if let Some(front) = front {
        distinct(source, front)?;
        distinct(front, rear)?;
    } else if defaults.iter().any(|id| id.eq_ignore_ascii_case(&rear.id)) {
        return Err("後方出力が Windows の既定再生端点です".into());
    }
    Ok(())
}
