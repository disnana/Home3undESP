#![no_std]
#![forbid(unsafe_code)]

mod extract;
mod layout;
mod playout;
pub use extract::{Extractor, Mode, Scene};
pub use layout::{compile_layout, Bus, Output, Route, Speaker};
pub use playout::{ClockServo, ElasticBuffer, Fade};
pub const RATE: usize = 48_000;
pub const CEILING: f32 = 0.75;
pub const DEFAULT_GAIN: f32 = 0.12;
pub type Stereo = [f32; 2];

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidSetting;

#[inline]
pub fn limit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-CEILING, CEILING)
    } else {
        0.0
    }
}
