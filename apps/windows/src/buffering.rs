//! Queue sizes are in 48 kHz source frames except endpoint capacity and padding.
use crate::settings::OutputProfile;
use h3_audio::RATE;

pub fn legal_period(
    fundamental: u32,
    minimum: u32,
    maximum: u32,
    rate: u32,
    period_ms: u32,
) -> Option<u32> {
    if fundamental == 0 || minimum == 0 || minimum > maximum || maximum > rate {
        return None;
    }
    let goal = rate
        .checked_mul(period_ms)?
        .div_ceil(1000)
        .clamp(minimum, maximum);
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
            OutputProfile::Bluetooth | OutputProfile::BluetoothStable => {
                (capture_period * 2).max(render_tick) + (render_tick / 4).clamp(24, 120) + 2
            }
        };
        let max_extra = match profile {
            OutputProfile::Standard => base.max(capacity.saturating_add(2).saturating_sub(base)),
            OutputProfile::Bluetooth | OutputProfile::BluetoothStable => {
                (burst * 4).clamp(480, 2880)
            }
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
        ((self.base + self.max_extra + self.burst) * 2)
            .max(capture_capacity * 2)
            .max(RATE / 4)
    }
    /// Submit enough for the next callback plus a bounded scheduler margin.
    /// A large endpoint allocation need not contain equally much queued audio.
    pub fn render_goal(&self) -> usize {
        match self.profile {
            OutputProfile::Standard => self.capacity,
            OutputProfile::Bluetooth | OutputProfile::BluetoothStable => {
                (2 * self.period + self.driver_extra).min(self.capacity)
            }
        }
    }
    pub fn host_goal(&self) -> usize {
        self.target() + self.source_frames(self.render_goal())
    }
    pub fn fifo_goal(&self, shared_host: Option<usize>) -> usize {
        shared_host
            .unwrap_or(0)
            .saturating_sub(self.source_frames(self.render_goal()))
            .max(self.target())
    }
    pub fn trim_target(
        &mut self,
        fill: usize,
        frames: usize,
        target: usize,
        shared: bool,
    ) -> Option<usize> {
        let slack = if shared { self.burst } else { 2 * self.burst };
        if (!shared && self.profile == OutputProfile::Standard) || fill <= target + slack {
            self.excess_frames = 0;
            return None;
        }
        self.excess_frames += frames;
        // Normal coalesced capture packets make short peaks. Only sustained
        // excess warrants inspecting the queue for reclaimable digital silence.
        let window = if shared { RATE / 16 } else { RATE / 8 };
        if self.excess_frames < window && fill <= target + 6 * self.burst {
            return None;
        }
        self.excess_frames = 0;
        Some((target + self.burst / 2).max(frames + 2))
    }
    pub fn capture_batch(&mut self, frames: usize) {
        // Allow normal coalesced capture packets to pass the next render wake.
        // Reserve space for larger stalls without raising the startup target.
        if self.profile != OutputProfile::Standard && frames > self.base && frames <= self.burst * 3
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
        if self.profile != OutputProfile::Standard {
            if render_late {
                let room = self.capacity.saturating_sub(2 * self.period);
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
        let step = if self.profile != OutputProfile::Standard {
            self.burst
        } else {
            self.source_frames(self.period)
        };
        if starvation {
            self.extra = (self.extra + step).min(self.max_extra);
            self.stable = 0;
        } else if self.profile != OutputProfile::Standard && self.extra > 0 {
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
        assert_eq!(legal_period(48, 48, 480, 48000, 4), Some(192));
        assert_eq!(legal_period(48, 48, 480, 48000, 8), Some(384));
        assert_eq!(legal_period(48, 48, 288, 48000, 8), Some(288));
        assert_eq!(legal_period(128, 64, 200, 48000, 4), Some(128));
        assert_eq!(legal_period(441, 441, 441, 44100, 4), Some(441));
        for (q, min, max) in [(0, 3, 5), (3, 5, 5), (48, 480, 240), (48, 0, 480)] {
            assert!(legal_period(q, min, max, 48000, 4).is_none());
        }
    }
    #[test]
    fn independent_rates_share_one_host_budget_and_can_reclaim_only_excess_silence() {
        let mut direct = Buffering::new(OutputProfile::Standard, RATE, 480, 1440, 480);
        let rear = Buffering::new(OutputProfile::Bluetooth, 44100, 147, 1323, 480);
        let goal = direct.host_goal().max(rear.host_goal());
        for b in [&direct, &rear] {
            assert_eq!(
                b.fifo_goal(Some(goal)) + b.source_frames(b.render_goal()),
                goal
            );
        }
        let target = direct.fifo_goal(Some(goal));
        assert_eq!(direct.trim_target(target, 480, target, true), None);
        assert_eq!(
            direct.trim_target(target + 480 * 7, 480, target, true),
            Some(target + 240)
        );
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
        assert_eq!(g, 294);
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
        assert_eq!(b.trim_target(t + 3 * 480, 160, t, false), None);
        assert_eq!(b.trim_target(t + 7 * 480, 160, t, false), Some(t + 240));
        let mut s = Buffering::new(OutputProfile::Standard, RATE, 480, 1440, 480);
        assert_eq!(
            (
                s.target(),
                s.render_goal(),
                s.trim_target(8000, 480, 1440, false)
            ),
            (1440, 1440, None)
        );
    }
}
