use h3_audio::{Stereo, RATE};

// Repair at most two 10 ms packets per discontinuity. Longer stalls require
// re-priming the outputs instead of accumulating an arbitrary amount of audio.
const MAX_GAP: usize = RATE / 50;
const EDGE: usize = RATE / 1000;

#[derive(Default)]
pub struct CaptureTimeline {
    expected: Option<u64>,
}

impl CaptureTimeline {
    /// Positions are the first frame of each nonempty WASAPI packet, in stream
    /// frames. A timestamp error invalidates the anchor, but the PCM is usable.
    /// None requests a restart when a reported discontinuity cannot be repaired.
    pub fn missing(
        &mut self,
        position: Option<u64>,
        frames: u32,
        discontinuity: bool,
    ) -> Option<usize> {
        let previous = self.expected;
        self.expected = position.and_then(|n| n.checked_add(u64::from(frames)));
        if !discontinuity {
            return Some(0);
        }
        self.expected?;
        let gap = position?.checked_sub(previous?)?;
        (gap <= MAX_GAP as u64).then_some(gap as usize)
    }
}

/// Fill only the missing positions. Short gaps interpolate between the two
/// known neighbours. Longer gaps fade to and from silence within one ms.
pub fn bridge(last: Stereo, next: Stereo, frames: usize) -> impl Iterator<Item = Stereo> {
    let distance = frames + 1;
    let step = 1. / distance.min(EDGE) as f32;
    (1..distance).map(move |i| {
        let left = (1. - i as f32 * step).max(0.);
        let right = (1. - (distance - i) as f32 * step).max(0.);
        [
            last[0] * left + next[0] * right,
            last[1] * left + next[1] * right,
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::levels::Front;

    #[test]
    fn flagged_packets_use_the_gap_between_two_trusted_positions() {
        let mut clock = CaptureTimeline::default();
        assert_eq!(clock.missing(Some(5000), 480, true), None);
        assert_eq!(clock.missing(Some(5480), 120, true), Some(0));
        assert_eq!(
            clock.missing(Some(5600 + MAX_GAP as u64), 240, true),
            Some(MAX_GAP)
        );
        assert_eq!(
            clock.missing(Some(5841 + 2 * MAX_GAP as u64), 240, true),
            None
        );
        assert_eq!(clock.missing(Some(10), 240, true), None);
        assert_eq!(clock.missing(Some(250), 60, true), Some(0));
    }

    #[test]
    fn an_untrusted_timestamp_preserves_unflagged_pcm_and_invalidates_the_anchor() {
        let mut clock = CaptureTimeline::default();
        assert_eq!(clock.missing(Some(0), 480, false), Some(0));
        assert_eq!(clock.missing(None, 480, false), Some(0));
        assert_eq!(clock.missing(Some(960), 480, true), None);
        assert_eq!(clock.missing(None, 480, true), None);
        assert_eq!(clock.missing(Some(1920), 480, false), Some(0));
        assert_eq!(clock.missing(Some(u64::MAX), 480, true), None);
        assert_eq!(clock.missing(Some(0), 480, true), None);
    }

    #[test]
    fn bridge_keeps_stereo_and_tapers_long_gaps_at_both_edges() {
        assert_eq!(bridge([1., -0.5], [0.5, 1.], 1).next(), Some([0.75, 0.25]));
        assert_eq!(bridge([1.; 2], [1.; 2], 0).count(), 0);
        let mut prev = [1., -1.];
        let edges = bridge(prev, [-0.25, 0.75], MAX_GAP);
        for (i, out) in edges.chain([[-0.25, 0.75]]).enumerate() {
            assert!(prev
                .into_iter()
                .zip(out)
                .all(|(a, b)| (a - b).abs() <= 1. / EDGE as f32 + 1e-6));
            if (EDGE..MAX_GAP - EDGE).contains(&i) {
                assert_eq!(out, [0.; 2]);
            }
            prev = out;
        }
    }

    #[test]
    fn a_small_gap_preserves_a_marker_already_in_the_half_second_front_delay() {
        let mut clock = CaptureTimeline::default();
        let mut direct = Front::new(500);
        let marker = [0.3, -0.55];
        assert_eq!(clock.missing(Some(0), 480, false), Some(0));
        for i in 0..480 {
            direct.frame(if i == 10 { marker } else { [0.; 2] }, 1.);
        }
        let missing = clock.missing(Some(600), 480, true).unwrap();
        for frame in bridge([0.; 2], [0.; 2], missing) {
            direct.frame(frame, 1.);
        }
        for _ in 600..RATE / 2 + 10 {
            assert_eq!(direct.frame([0.; 2], 1.), [0.; 2]);
        }
        assert_eq!(direct.frame([0.; 2], 1.), marker);
    }
}
