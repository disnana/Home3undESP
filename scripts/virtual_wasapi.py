"""Drive the opt-in Windows integration test through Wine/PulseAudio null sinks.

Both sink names and the test-only environment variables are deliberate. No default
device or volume is changed. The caller provides the Windows Rust test executable.
"""
from array import array
import json
import math
import os
from pathlib import Path
import random
import subprocess
import sys
from tempfile import TemporaryDirectory
import wave

sinks = json.loads(subprocess.check_output(["pactl", "-f", "json", "list", "sinks"]))
for name in ("h3_front", "h3_rear"):
    if not any(s["name"] == name and s["driver"] == "module-null-sink.c" for s in sinks):
        sys.exit(f"Missing PulseAudio null sink {name}")

with TemporaryDirectory() as tmp:
    fixture, recording = Path(tmp) / "front.wav", Path(tmp) / "rear.pcm"
    rng = random.Random(1784)
    block = array("h", (int(6000 * math.sin(2 * math.pi * 389 * (i // 2) / 48000))
                        + rng.randint(-5000, 5000) for i in range(96000)))
    if sys.byteorder != "little":
        block.byteswap()
    with wave.open(str(fixture), "wb") as w:
        w.setparams((2, 2, 48000, 0, "NONE", "NONE"))
        for _ in range(60):
            w.writeframesraw(block.tobytes())

    with recording.open("wb") as sink:
        rec = subprocess.Popen(["parec", "--device=h3_rear.monitor", "--rate=48000",
                                "--channels=2", "--format=s16le", "--raw", "--latency-msec=30"],
                               stdout=sink)
        try:
            source = subprocess.Popen(["paplay", "--device=h3_front", str(fixture)])
            try:
                env = dict(os.environ, H3_TEST_FRONT="Speakers (H3_Front)",
                           H3_TEST_REAR="Speakers (H3_Rear)")
                subprocess.run(["wine", sys.argv[1], "stream_between_named_virtual_endpoints",
                                "--ignored", "--nocapture"], env=env, timeout=60, check=True)
            finally:
                source.terminate()
                source.wait()
        finally:
            rec.terminate()
            rec.wait()

    pcm = array("h")
    pcm.frombytes(recording.read_bytes())
    if sys.byteorder != "little":
        pcm.byteswap()
    peak = max(map(abs, pcm), default=0)
    print(f"monitor_frames={len(pcm)//2} peak_pcm16={peak} nonzero_samples={sum(v != 0 for v in pcm)}")
    if not 10 < peak <= 24576:
        sys.exit("Rear virtual sink did not receive a bounded, audible signal")
