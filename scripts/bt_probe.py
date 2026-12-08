"""Generate quiet stereo markers or measure a common-clock front/rear recording."""
from argparse import ArgumentParser
from array import array
import json
import math
from pathlib import Path
import random
from statistics import median
import sys
import wave

MARKERS_MS = (800, 1850, 3260, 4380, 5810, 7070, 8140, 9490)
DURATION_MS = 10400


def stimulus():
    rate = 48000
    rng = random.Random(31337)
    samples = array("h", [0]) * (rate * DURATION_MS // 1000 * 2)
    length = rate * 80 // 1000
    for start in MARKERS_MS:
        index = 2 * (start * rate // 1000)
        for i in range(length):
            gain = min(1.0, i / 96, (length - 1 - i) / 96)
            # Independent channels keep energy in both the front and rear buses.
            for c in (0, 1):
                samples[index + i * 2 + c] = int(gain * rng.randint(-4096, 4096))
    return samples


def generate(path):
    samples = stimulus()
    if sys.byteorder != "little":
        samples.byteswap()
    with wave.open(str(path), "wb") as w:
        w.setparams((2, 2, 48000, 0, "NONE", "NONE"))
        w.writeframes(samples.tobytes())


def onsets(envelope):
    ordered = sorted(envelope)
    floor = ordered[len(ordered) // 2]
    peak = ordered[len(ordered) * 99 // 100]
    if peak < max(12, floor * 4):
        raise ValueError("Markers are weak compared with the background on a channel")
    threshold = floor + (peak - floor) * 0.22
    starts = []
    above = 0
    for i, level in enumerate(envelope):
        above = above + 1 if level > threshold else 0
        if above == 4 and (not starts or i - starts[-1] > 350):
            starts.append(i - 3)
    if len(starts) != len(MARKERS_MS):
        raise ValueError(f"Expected {len(MARKERS_MS)} isolated markers, detected {len(starts)}")
    for i in range(1, len(starts)):
        expected = MARKERS_MS[i] - MARKERS_MS[i - 1]
        if abs(starts[i] - starts[i - 1] - expected) > 200:
            raise ValueError("Marker spacing differs from the test signal")
    return starts


def measure(path):
    with wave.open(str(path), "rb") as w:
        rate = w.getframerate()
        if w.getnchannels() != 2 or w.getsampwidth() != 2 or not 16000 <= rate <= 192000:
            raise ValueError("Use a stereo PCM16 WAV with the two microphones on one recorder")
        if not rate <= w.getnframes() <= rate * 60:
            raise ValueError("Use a 1–60 second recording containing the full marker sequence")
        n_ms = w.getnframes() * 1000 // rate
        envelopes = [[], []]
        for ms in range(n_ms):
            # Integer boundaries preserve the time base at 44.1 kHz.
            count = (ms + 1) * rate // 1000 - ms * rate // 1000
            block = array("h")
            block.frombytes(w.readframes(count))
            if len(block) != 2 * count:
                raise ValueError("Truncated WAV")
            if sys.byteorder != "little":
                block.byteswap()
            for c in (0, 1):
                envelopes[c].append(math.sqrt(sum(x * x for x in block[c::2]) / count))
    front, rear = map(onsets, envelopes)
    delta = [b - a for a, b in zip(front, rear)]
    return {"measurement": "rear minus front arrival at two recording channels",
            "bin_ms": 1, "rate_hz": rate, "per_marker_ms": delta, "median_ms": median(delta),
            "min_ms": min(delta), "max_ms": max(delta)}


def self_test():
    from tempfile import TemporaryDirectory
    with TemporaryDirectory() as tmp:
        path = Path(tmp) / "recording.wav"
        generate(path)
        assert measure(path)["max_ms"] == 0
        samples = stimulus()
        delay = 73 * 48
        samples[1::2] = array("h", [0]) * delay + samples[0:-delay * 2:2]
        if sys.byteorder != "little":
            samples.byteswap()
        with wave.open(str(path), "wb") as w:
            w.setparams((2, 2, 48000, 0, "NONE", "NONE"))
            w.writeframes(samples.tobytes())
        assert measure(path)["per_marker_ms"] == [73] * len(MARKERS_MS)
        try:
            onsets([0.] * 1000)
        except ValueError:
            return
        raise ValueError("Silent recording was accepted")


if __name__ == "__main__":
    p = ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="command", required=True)
    sub.add_parser("generate").add_argument("wav", type=Path)
    sub.add_parser("measure").add_argument("wav", type=Path)
    sub.add_parser("self-test")
    args = p.parse_args()
    try:
        if args.command == "generate":
            generate(args.wav)
        elif args.command == "measure":
            print(json.dumps(measure(args.wav), indent=2))
        else:
            self_test()
            print("PCM probe and known 73 ms offset passed")
    except (ValueError, OSError, wave.Error) as error:
        p.exit(1, f"{error}\n")
