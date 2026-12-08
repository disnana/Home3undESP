"""Test WASAPI on an isolated Wine/PulseAudio server with named null sinks."""
import argparse
from array import array
from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import random
import subprocess
import sys
import time
from tempfile import TemporaryDirectory
import wave

import bt_probe

LANES = "front-left,front-right,rear-left,rear-right"


@contextmanager
def background(cmd, **kwargs):
    p = subprocess.Popen(cmd, **kwargs)
    try:
        yield p
    finally:
        if p.poll() is None:
            p.terminate()
        p.wait(timeout=10)


def null_endpoint(name):
    sinks = json.loads(subprocess.check_output(["pactl", "-f", "json", "list", "sinks"]))
    for sink in sinks:
        if sink["name"] == name and sink["driver"] == "module-null-sink.c":
            return f"Speakers ({sink['description']})"
    raise ValueError(f"Missing PulseAudio null sink {name}")


@contextmanager
def paired_sinks():
    # Both stereo endpoints feed disjoint channels of ONE clocked sink. A
    # single four-channel monitor captures the physical lane indices together.
    bus = f"h3_probe_{os.getpid()}"
    modules = []

    def load(module, *options):
        ident = subprocess.check_output(["pactl", "load-module", module, *options], text=True)
        modules.append(str(int(ident.strip())))

    try:
        load("module-null-sink", f"sink_name={bus}", "channels=4", "rate=48000",
             f"channel_map={LANES}")
        for side, lanes in [("front", "front-left,front-right"), ("rear", "rear-left,rear-right")]:
            name = f"{bus}_{side}"
            load("module-remap-sink", f"sink_name={name}", f"master={bus}", "channels=2",
                 "channel_map=front-left,front-right", f"master_channel_map={lanes}",
                 "remix=no", f"sink_properties=device.description={name}")
        yield bus, bus + "_front", bus + "_rear"
    finally:
        for ident in reversed(modules):
            subprocess.run(["pactl", "unload-module", ident], check=True)


def report(log):
    return json.loads(next(line[len("H3_VIRTUAL "):] for line in log.splitlines()
                           if line.startswith("H3_VIRTUAL ")))


def as_pcm(path):
    pcm = array("h")
    pcm.frombytes(path.read_bytes())
    if sys.byteorder != "little":
        pcm.byteswap()
    return pcm


def music_trial(tmp, exe, profile, rear):
    fixture, recording = tmp / "music.wav", tmp / "rear.pcm"
    rng = random.Random(1784)
    block = array("h", (int(6000 * math.sin(2 * math.pi * 389 * (i // 2) / 48000))
                        + rng.randint(-5000, 5000) for i in range(96000)))
    if sys.byteorder != "little":
        block.byteswap()
    with wave.open(str(fixture), "wb") as w:
        w.setparams((2, 2, 48000, 0, "NONE", "NONE"))
        for _ in range(60):
            w.writeframesraw(block.tobytes())
    env = dict(os.environ, H3_TEST_FRONT=null_endpoint("h3_front"),
               H3_TEST_REAR=null_endpoint(rear), H3_TEST_PROFILE=profile)
    with recording.open("wb") as sink, background(
        ["parec", "--device=" + rear + ".monitor", "--rate=48000", "--channels=2",
         "--format=s16le", "--raw", "--latency-msec=30"], stdout=sink
    ), background(["paplay", "--device=h3_front", str(fixture)]):
        result = subprocess.run(["wine", exe, "stream_between_named_virtual_endpoints",
                                 "--ignored", "--nocapture"], env=env, timeout=60,
                                stdout=subprocess.PIPE, text=True)
        print(result.stdout, flush=True)
        result.check_returncode()
    pcm = as_pcm(recording)
    peak = max(map(abs, pcm), default=0)
    if not 10 < peak <= 24576:
        raise ValueError("Rear virtual sink did not receive a bounded, audible signal")
    return dict(report(result.stdout), peak_pcm16=peak, nonzero_samples=sum(v != 0 for v in pcm),
                sink=rear)


def arrival_trial(tmp, exe, bus, front, rear, profile=None):
    raw, log = tmp / "lanes.pcm", tmp / "stream.log"
    probe = tmp / "markers.wav"
    cmd = ["parec", "--device=" + bus + ".monitor", "--rate=48000", "--channels=4",
           "--channel-map=" + LANES, "--format=s16le", "--raw", "--latency-msec=20"]
    with raw.open("wb") as sink, background(cmd, stdout=sink):
        if profile is None:
            # Inject identical front and rear lanes in the same playback stream.
            samples = bt_probe.stimulus()
            quad = array("h", [0]) * (len(samples) * 2)
            quad[0::4] = quad[2::4] = samples[0::2]
            quad[1::4] = quad[3::4] = samples[1::2]
            if sys.byteorder != "little":
                quad.byteswap()
            subprocess.run(["pacat", "--device=" + bus, "--channels=4", "--channel-map=" + LANES,
                            "--format=s16le", "--rate=48000", "--raw"], input=quad.tobytes(),
                           check=True, timeout=18)
        else:
            bt_probe.generate(probe)
            env = dict(os.environ, H3_TEST_FRONT=f"Speakers ({front})", H3_TEST_REAR=f"Speakers ({rear})",
                       H3_TEST_PROFILE=profile, H3_TEST_PROBE="1")
            bed = ["pacat", "--playback", "--device=" + front, "--rate=48000", "--channels=2",
                   "--format=s16le", "--latency-msec=20", "--raw", "/dev/zero"]
            with background(bed), log.open("w") as f, background(
                ["wine", exe, "stream_between_named_virtual_endpoints", "--ignored", "--nocapture"],
                stdout=f, env=env
            ) as worker:
                until = time.monotonic() + 30
                while "H3_PROBE_READY" not in log.read_text():
                    if worker.poll() is not None or time.monotonic() > until:
                        raise RuntimeError("WASAPI did not arm: " + log.read_text())
                    time.sleep(0.1)
                subprocess.run(["paplay", "--device=" + front, str(probe)], check=True, timeout=18)
                if worker.wait(timeout=18):
                    raise RuntimeError(log.read_text())
        time.sleep(0.4)
    pcm = as_pcm(raw)
    frames = len(pcm) // 4
    stereo = array("h", [0]) * (2 * frames)
    stereo[0::2], stereo[1::2] = pcm[0:frames*4:4], pcm[2:frames*4:4]
    if sys.byteorder != "little":
        stereo.byteswap()
    paired = tmp / "paired.wav"
    with wave.open(str(paired), "wb") as w:
        w.setparams((2, 2, 48000, 0, "NONE", "NONE"))
        w.writeframes(stereo.tobytes())
    result = bt_probe.measure(paired)
    if profile is None:
        if any(result["per_marker_ms"]):
            raise ValueError(f"Simultaneous test lanes differ: {result}")
        return result["per_marker_ms"]
    return dict(report(log.read_text()), virtual_monitor_arrivals=result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe")
    parser.add_argument("--profile", choices=["both", "standard", "bluetooth"], default="both")
    parser.add_argument("--rear", default="h3_rear", help="null sink used by the music test")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--reverse", action="store_true", help="measure Bluetooth first")
    parser.add_argument("--arrival", action="store_true", help="measure arrivals on one four-channel bus")
    args = parser.parse_args()
    if args.rear == "h3_front":
        parser.error("The two test monitors must be different")
    null_endpoint("h3_front")
    null_endpoint(args.rear)
    profiles = ["standard", "bluetooth"] if args.profile == "both" else [args.profile]
    if args.reverse:
        profiles.reverse()
    with TemporaryDirectory() as directory:
        tmp = Path(directory)
        if args.arrival:
            with paired_sinks() as endpoints:
                zero = arrival_trial(tmp, args.exe, *endpoints)
                rows = [dict(arrival_trial(tmp, args.exe, *endpoints, p), same_bus_check_ms=zero)
                        for p in profiles]
        else:
            rows = [music_trial(tmp, args.exe, p, args.rear) for p in profiles]
    data = json.dumps(rows, indent=2)
    print(data)
    if args.json:
        args.json.write_text(data + "\n")
