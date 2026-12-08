//! Queue sizes are in 48 kHz source frames except endpoint capacity and padding.
use crate::settings::OutputProfile;
use h3_audio::RATE;

pub fn legal_period(fundamental: u32, minimum: u32, maximum: u32, rate: u32) -> Option<u32> {
    if fundamental == 0 || minimum == 0 || minimum > maximum || maximum > rate {
        return None;
    }
    // Four milliseconds keeps wakeup cost bounded on a small laptop.
    let goal = (rate * 4).div_ceil(1000).clamp(minimum, maximum);
    let steps = goal.div_ceil(fundamental).min(maximum / fundamental);
    let frames = steps * fundamental;
    (frames >= minimum).then_some(frames)
}

pub struct Buffering {
    profile: OutputProfile,
    rate: usize,
    period: usize,
    capacity: usize,
    burst: usize,
    base: usize,
    extra: usize,
    max_extra: usize,
    stable: usize,
    driver_extra: usize,
    driver_stable: usize,
    excess_frames: usize,
}

impl Buffering {
    pub fn new(
        profile: OutputProfile,
        rate: usize,
        period: usize,
        capacity: usize,
        capture_period: usize,
    ) -> Self {
        let render_tick = (period * RATE).div_ceil(rate);
        let burst = capture_period.max(render_tick);
        let base = match profile {
            OutputProfile::Standard => (render_tick * 3).max(720),
            // Loopback delivery and render wakes are independent. A delayed
            // capture callback can deliver two source periods together.
            OutputProfile::Bluetooth => {
                (capture_period * 2).max(render_tick) + (render_tick / 4).clamp(24, 120) + 2
            }
        };
        let max_extra = match profile {
            OutputProfile::Standard => base.max(capacity.saturating_add(2).saturating_sub(base)),
            OutputProfile::Bluetooth => (burst * 4).clamp(480, 2880),
        };
        Self {
            profile,
            rate,
            period,
            capacity,
            burst,
            base,
            extra: 0,
            max_extra,
            stable: 0,
            driver_extra: 0,
            driver_stable: 0,
            excess_frames: 0,
        }
    }
    pub fn source_frames(&self, output_frames: usize) -> usize {
        (output_frames * RATE).div_ceil(self.rate)
    }
    pub fn target(&self) -> usize {
        self.base + self.extra
    }
    pub fn buffer_size(&self, capture_capacity: usize) -> usize {
        ((self.base + self.max_extra + self.burst) * 2).max(capture_capacity * 2)
    }
    /// Submit enough for the next callback plus a bounded scheduler margin.
    /// A large endpoint allocation need not contain equally much queued audio.
    pub fn render_goal(&self) -> usize {
        match self.profile {
            OutputProfile::Standard => self.capacity,
            OutputProfile::Bluetooth => {
                let guard = self.period.div_ceil(2) + self.driver_extra;
                (self.period + guard).min(self.capacity)
            }
        }
    }
    pub fn trim_target(&mut self, fill: usize, frames: usize) -> Option<usize> {
        let target = self.target();
        if self.profile == OutputProfile::Standard || fill <= target + 2 * self.burst {
            self.excess_frames = 0;
            return None;
        }
        self.excess_frames += frames;
        // Normal coalesced capture packets make short peaks. Only sustained
        // excess or a backlog of six extra periods warrants skipping content.
        if self.excess_frames < RATE / 8 && fill <= target + 6 * self.burst {
            return None;
        }
        self.excess_frames = 0;
        Some((target + self.burst / 2).max(frames + 2))
    }
    pub fn capture_batch(&mut self, frames: usize) {
        // Allow normal coalesced capture packets to pass the next render wake.
        // A much larger backlog is handled separately by the short crossfade.
        if self.profile == OutputProfile::Bluetooth
            && frames > self.base
            && frames <= self.burst * 3
        {
            self.extra = self.extra.max((frames + 2 - self.base).min(self.max_extra));
            self.stable = 0;
        }
    }
    pub fn write_frames(
        &self,
        padding: usize,
        fill: usize,
        render_event: bool,
        stopping: bool,
    ) -> usize {
        let wanted = self.render_goal().saturating_sub(padding);
        if self.profile == OutputProfile::Standard || stopping {
            return wanted;
        }
        // A capture packet may arrive just after the render wake. With enough
        // audio already submitted, leave headroom for it instead of committing
        // a whole extra block of concealed audio. The 0.2% is the servo limit.
        let ready = (fill.saturating_sub(3) as u64 * self.rate as u64 * 1000 / (RATE as u64 * 1002))
            as usize;
        let due = if render_event {
            self.period.saturating_sub(padding)
        } else {
            0
        };
        wanted.min(ready.max(due))
    }
    pub fn observe(&mut self, starvation: bool, render_late: bool, frames: usize) {
        // Missed render wakes need headroom in the driver. Extra source FIFO
        // cannot protect frames that have not yet been submitted to WASAPI.
        if self.profile == OutputProfile::Bluetooth {
            if render_late {
                let room = self
                    .capacity
                    .saturating_sub(self.period + self.period.div_ceil(2));
                self.driver_extra = (self.driver_extra + self.period)
                    .min(room)
                    .min(3 * self.period);
                self.driver_stable = 0;
            } else if self.driver_extra > 0 {
                self.driver_stable += frames;
                if self.driver_stable >= RATE * 5 {
                    self.driver_extra = self.driver_extra.saturating_sub(self.period.div_ceil(2));
                    self.driver_stable = 0;
                }
            }
        }
        let step = if self.profile == OutputProfile::Bluetooth {
            self.burst
        } else {
            self.source_frames(self.period)
        };
        if starvation {
            self.extra = (self.extra + step).min(self.max_extra);
            self.stable = 0;
        } else if self.profile == OutputProfile::Bluetooth && self.extra > 0 {
            self.stable += frames;
            if self.stable >= RATE * 3 {
                self.extra = self.extra.saturating_sub((step / 2).max(1));
                self.stable = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn period_is_supported_and_quantized() {
        assert_eq!(legal_period(48, 48, 480, 48000), Some(192));
        assert_eq!(legal_period(128, 64, 200, 48000), Some(128));
        assert_eq!(legal_period(441, 441, 441, 44100), Some(441));
        for (q, min, max) in [(0, 3, 5), (3, 5, 5), (48, 480, 240), (48, 0, 480)] {
            assert!(legal_period(q, min, max, 48000).is_none());
        }
    }
    #[test]
    fn bluetooth_adds_margin_after_gaps_then_returns_to_its_budget() {
        let mut b = Buffering::new(OutputProfile::Bluetooth, 44100, 147, 1323, 480);
        let t = b.target();
        assert!(b.buffer_size(1440) > t + 2 * 480);
        let g = b.render_goal();
        assert_eq!(b.write_frames(147, 0, true, false), 0);
        assert_eq!(b.write_frames(100, 0, true, false), 47);
        assert_eq!(b.write_frames(147, 0, false, false), 0);
        assert_eq!(b.write_frames(147, 480, false, false), g - 147);
        assert_eq!(b.source_frames(147), 160);
        assert_eq!(g, 221);
        b.observe(false, true, 160);
        assert!(b.render_goal() > g);
        assert_eq!(b.target(), t);
        b.capture_batch(1440);
        assert!(b.target() >= 1442);
        for _ in 0..50 {
            b.observe(true, false, 160);
        }
        assert!(b.target() > t && b.target() <= t + 2880 && b.render_goal() <= 1323);
        for _ in 0..25000 {
            b.observe(false, false, 160);
        }
        assert_eq!((b.target(), b.render_goal()), (t, g));
        assert_eq!(b.trim_target(t + 3 * 480, 160), None);
        assert_eq!(b.trim_target(t + 7 * 480, 160), Some(t + 240));
        let mut s = Buffering::new(OutputProfile::Standard, RATE, 480, 1440, 480);
        assert_eq!(
            (s.target(), s.render_goal(), s.trim_target(8000, 480)),
            (1440, 1440, None)
        );
    }
}
