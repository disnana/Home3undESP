"""Validate invariants; host scheduling tails are observations, not CI gates."""
import json
import sys
from pathlib import Path

report = json.loads(Path(sys.argv[1]).read_text())
assert len(report["dsp"]) == 24
for trial in report["dsp"]:
    t = trial["timing"]
    assert trial["allocations"] == 0, trial
    assert 0 < t["p50_ns"] <= t["p95_ns"] <= t["p99_ns"] <= t["p99_9_ns"] <= t["max_ns"]
    if "cpu_trial_blocks" in trial:
        assert trial["cpu_trial_blocks"] > 0 and trial["cpu_trial_wall_seconds"] >= 0.4
        assert trial["cpu_trial_time_100ns"] and trial["cpu_pct_realtime_budget"] > 0, trial
for series in report["quality"]:
    for sample in series:
        assert sample["peak"] <= 0.75
        if sample["signal"] in ("mono", "silence"):
            assert sample["peak"] < 1e-5
for sample in report["latency"]:
    assert sample["differential_onset_frames"] == round(sample["configured_delay_ms"] * 48)
for net in report["network"]:
    assert net["loop_allocations"] == 0
    assert abs(net["residual_ppm"]) < 80
    assert net["peak_span_frames"] <= 16 * 120
    if net["impaired"]:
        assert net["reordered"] and net["concealed_packets"] and net["replay_rejected"]
    else:
        assert net["late_packets"] == net["concealed_packets"] == net["resyncs"] == 0
print("DSP, allocation and virtual-network invariants passed")
