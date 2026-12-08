"""Deterministic PCM tests for the virtual front/rear measurement, without audio devices."""
from array import array
import unittest

from bt_probe import MARKERS_MS
from virtual_wasapi import measure_dual


class DualMeasurementTest(unittest.TestCase):
    def test_live_delay_gain_and_unaligned_stereo_gap(self):
        pcm = array("h", [0]) * ((MARKERS_MS[-1] + 250) * 48 * 4)
        for marker, ms in enumerate(MARKERS_MS):
            front_ms = ms + (120 if marker >= 4 else 0)
            rear_level = round(400 * 10 ** (6 / 20)) if marker >= 4 else 400
            for frame in range(80 * 48):
                sign = 1 if frame % 2 else -1
                front = 4 * (48 * front_ms + frame)
                rear = 4 * (48 * ms + frame)
                # The direct pair has energy on the right only. The rear pair
                # is anti-phase, so summing sample values would erase it.
                pcm[front + 1] = 1000 * sign
                if marker == 4 and 1003 <= frame < 1003 + 4 * 48:
                    continue
                pcm[rear + 2], pcm[rear + 3] = rear_level * sign, -rear_level * sign

        result = measure_dual(pcm)
        self.assertEqual(result["virtual_monitor_arrivals"]["per_marker_ms"], [0]*4 + [-120]*4)
        self.assertNotIn("median_ms", result["virtual_monitor_arrivals"])
        self.assertEqual(result["observed_front_delay_step_ms"], 120)
        self.assertAlmostEqual(result["observed_rear_gain_step_db"], 6, delta=0.02)
        zeros = result["longest_stereo_zero_in_marker"]
        self.assertEqual(zeros["front"]["max_frames"], 0)
        self.assertEqual(zeros["rear"]["per_marker_frames"], [0, 0, 0, 0, 192, 0, 0, 0])
        self.assertEqual(zeros["rear"]["max_frames"], 192)

    def test_silent_and_partial_recordings_are_rejected(self):
        for pcm in (array("h", [0]) * (48000 * 4), array("h", [0]) * (48000 * 4 + 1)):
            with self.assertRaises(ValueError):
                measure_dual(pcm)


if __name__ == "__main__":
    unittest.main()
