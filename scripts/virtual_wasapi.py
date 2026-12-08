"""Test WASAPI on an isolated Wine/PulseAudio server with named null sinks."""
import argparse
from array import array
from contextlib import contextmanager, ExitStack, nullcontext
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import random
import subprocess
from statistics import median, quantiles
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
def removable_null_sink(name):
    module = int(subprocess.check_output([
        "pactl", "load-module", "module-null-sink", "sink_name=" + name,
        "sink_properties=device.description=" + name, "rate=48000"
    ], text=True, timeout=8))

    def remove():
        nonlocal module
        if module is not None:
            subprocess.run(["pactl", "unload-module", str(module)], check=True, timeout=8)
            module = None

    try:
        yield remove
    finally:
        remove()


def wait_marker(worker, log, tag, deadline):
    while True:
        contents = log.read_text(errors="replace")
        for line in contents.splitlines():
            if line == tag or line.startswith(tag + " "):
                return line[len(tag):].strip()
        if worker.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError(f"Worker did not report {tag}:\n{contents}")
        time.sleep(0.02)


def require_playing(worker, log, seconds):
    try:
        worker.wait(timeout=seconds)
    except subprocess.TimeoutExpired:
        if "H3_DEVICE_LOSS_STOP " not in log.read_text(errors="replace"):
            return
    raise RuntimeError("Audio stopped with all endpoints present:\n" + log.read_text(errors="replace"))


def device_loss_trial(tmp, exe, role, profile):
    """Observe natural WASAPI failure after a single pinned endpoint disappears."""
    roles = ("source", "front", "rear")
    timeout = 3.0
    idle = timeout + 1.0
    previous_default = subprocess.check_output(["pactl", "get-default-sink"], text=True).strip()
    names = {r: f"h3_loss_{os.getpid()}_{role}_{r}" for r in roles}
    cmd = ["wine", exe, "stream_between_named_virtual_endpoints", "--ignored", "--nocapture"]
    tmp.mkdir(exist_ok=True, parents=True)
    log = tmp / "stream.log"
    with ExitStack() as scope:
        removers = {r: scope.enter_context(removable_null_sink(n)) for r, n in names.items()}
        windows_names = {r: null_endpoint(n) for r, n in names.items()}
        env = dict(os.environ, H3_TEST_FRONT=windows_names["source"], H3_TEST_DIRECT=windows_names["front"],
                   H3_TEST_REAR=windows_names["rear"], H3_TEST_PROFILE=profile, H3_TEST_DEVICE_LOSS=role)
        bed = ["pacat", "--playback", "--device=" + names["source"], "--rate=48000", "--channels=2",
               "--format=s16le", "--latency-msec=20", "--raw", "/dev/zero"]
        with log.open("w") as out, background(bed) as player, background(
            cmd, env=env, stdout=out, stderr=subprocess.STDOUT
        ) as worker:
            wait_marker(worker, log, "H3_PROBE_READY", time.monotonic() + 30)
            require_playing(worker, log, 0.3)  # active playback of digital silence
            if player.poll() is not None:
                raise RuntimeError("Source player exited before the idle check")
            player.terminate()
            player.wait(timeout=5)
            # Idle longer than the allowed device loss response: a simple
            # no-packets watchdog would already have stopped a legitimate session.
            require_playing(worker, log, idle)
            with background(bed) as resumed:
                require_playing(worker, log, 0.3)
                if resumed.poll() is not None:
                    raise RuntimeError("Source player did not resume")
                if subprocess.check_output(["pactl", "get-default-sink"], text=True).strip() != previous_default:
                    raise RuntimeError("The default endpoint changed while arming the test")
                start = time.monotonic()
                removers[role]()
                payload = wait_marker(worker, log, "H3_DEVICE_LOSS_STOP", start + timeout)
                elapsed = time.monotonic() - start
            if worker.wait(timeout=8):
                raise RuntimeError(log.read_text(errors="replace"))
        stopped = json.loads(payload)
        if stopped["role"] != role or elapsed > timeout:
            raise RuntimeError(f"Unexpected response for {role} after {elapsed:.3f} s: {stopped}")
        # Re-enumerate through Windows in a fresh process, as a new manual
        # session would. The other two real endpoints must still be available.
        query = subprocess.run(cmd, env=dict(env, H3_TEST_LIST_ENDPOINTS="1"), text=True,
                               capture_output=True, check=True, timeout=20)
        active = json.loads(next(line.removeprefix("H3_ACTIVE_RENDER ") for line in query.stdout.splitlines()
                                 if line.startswith("H3_ACTIVE_RENDER ")))
        if any((name in active) != (r != role) for r, name in windows_names.items()):
            raise RuntimeError(f"Unexpected Windows endpoint list after removing {role}: {active}")
        if subprocess.check_output(["pactl", "get-default-sink"], text=True).strip() != previous_default:
            raise RuntimeError("Device loss also changed the default endpoint")
        return dict(stopped, profile=profile, player_stopped_seconds=idle, reenumerated=True,
                    host_unload_request_to_stop_observed_ms=round(elapsed*1000, 1))


@contextmanager
def paired_sinks(front_rate=48000):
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
                 f"rate={front_rate if side == 'front' else 48000}",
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


@dataclass
class Marker:
    onset_ms: int
    energy: int
    longest_zero_frames: int


def stereo_markers(pcm, lane):
    """Analyze one stereo pair on the 48 kHz four-channel virtual monitor."""
    if len(pcm) % 4 or not 48000 <= len(pcm) // 4 <= 60 * 48000:
        raise ValueError("Expected a complete 1–60 s four-channel PCM16 recording")
    left, right = pcm[lane::4], pcm[lane + 1::4]
    samples_per_ms = 48
    energy = [sum(v * v for v in left[i:i+samples_per_ms]) + sum(v * v for v in right[i:i+samples_per_ms])
              for i in range(0, len(left) - samples_per_ms + 1, samples_per_ms)]
    rms = [math.sqrt(e / (2 * samples_per_ms)) for e in energy]

    # The fixture contains isolated 80 ms bursts surrounded by digital silence.
    # Group interrupted parts of the same burst before estimating its own level.
    coarse = max(5, median(rms) * 4, max(rms) * 0.04)
    groups = []
    for i, level in enumerate(rms):
        if level > coarse:
            if not groups or i - groups[-1][1] > 300:
                groups.append([i, i])
            else:
                groups[-1][1] = i
    if len(groups) != len(bt_probe.MARKERS_MS):
        raise ValueError(f"Expected {len(bt_probe.MARKERS_MS)} stereo markers, detected {len(groups)}")

    markers = []
    for first, last in groups:
        if last - first < 6:
            raise ValueError("Stereo marker is too short")
        lo, hi = max(0, first - 4), min(len(rms), last + 5)
        upper_quartile = quantiles(rms[lo:hi], n=4, method="inclusive")[2]
        threshold = max(4, 0.16 * upper_quartile)
        onset = next((i for i in range(lo, hi - 2) if min(rms[i:i+3]) > threshold), None)
        if onset is None:
            raise ValueError("Stereo marker has no sustained onset")
        # Exclude the quiet edges of the stimulus. Count consecutive sample
        # frames where both channels are exactly zero, including unaligned gaps.
        start, stop = (first + 3) * samples_per_ms, (last - 2) * samples_per_ms
        longest = run = 0
        for left_sample, right_sample in zip(left[start:stop], right[start:stop]):
            run = run + 1 if left_sample == right_sample == 0 else 0
            longest = max(longest, run)
        markers.append(Marker(onset, sum(energy[lo:hi]), longest))
    for a, b, ta, tb in zip(markers, markers[1:], bt_probe.MARKERS_MS, bt_probe.MARKERS_MS[1:]):
        if abs((b.onset_ms - a.onset_ms) - (tb - ta)) > 200:
            raise ValueError("Stereo marker spacing differs from the test signal")
    return markers


def measure_dual(pcm):
    front, rear = (stereo_markers(pcm, lane) for lane in (0, 2))
    deltas = [r.onset_ms - f.onset_ms for f, r in zip(front, rear)]
    gains = [10 * math.log10(r.energy / f.energy) for f, r in zip(front, rear)]
    # Three settled markers on either side of the control change. Keep all
    # eight observations so outlying wakeups and gaps remain visible.
    before, after = median(deltas[:3]), median(deltas[-3:])
    quiet = {}
    for side, markers in (("front", front), ("rear", rear)):
        values = [m.longest_zero_frames for m in markers]
        quiet[side] = {"per_marker_frames": values, "max_frames": max(values)}
    return {
        "virtual_monitor_arrivals": {"measurement": "rear minus front stereo onset",
                                     "bin_ms": 1, "rate_hz": 48000, "per_marker_ms": deltas},
        "early_rear_minus_front_ms": before, "late_rear_minus_front_ms": after,
        "observed_front_delay_step_ms": before - after,
        "rear_minus_front_marker_energy_db": [round(g, 2) for g in gains],
        "observed_rear_gain_step_db": round(median(gains[-3:]) - median(gains[:3]), 2),
        "longest_stereo_zero_in_marker": quiet,
    }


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
    # A continuous music bed is always present. Count completely silent 2 ms
    # windows in the interior of the recorded output, including driver gaps.
    block_frames = 96
    levels = [max(map(abs, pcm[i:i+2*block_frames])) for i in range(0, len(pcm)-2*block_frames+1, 2*block_frames)]
    active = [i for i, p in enumerate(levels) if p > 10]
    interior = levels[active[0]+200:active[-1]-200]
    if len(interior) < 1000:
        raise ValueError("Too little continuous music captured")
    return dict(report(result.stdout), peak_pcm16=peak, nonzero_samples=sum(v != 0 for v in pcm),
                music_observation_ms=2*len(interior), music_silent_2ms_bins=interior.count(0),
                sink=rear)


def arrival_trial(tmp, exe, bus, front, rear, profile=None, dual_step=None):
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
            source = front if dual_step is None else "h3_front"
            env = dict(os.environ, H3_TEST_FRONT=f"Speakers ({front})" if dual_step is None else null_endpoint(source),
                       H3_TEST_REAR=f"Speakers ({rear})",
                       H3_TEST_PROFILE=profile, H3_TEST_PROBE="1")
            if dual_step is not None:
                env.update(H3_TEST_DIRECT=f"Speakers ({front})", H3_TEST_LIVE_DELAY=str(dual_step))
            bed = ["pacat", "--playback", "--device=" + source, "--rate=48000", "--channels=2",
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
                subprocess.run(["paplay", "--latency-msec=30", "--device=" + source, str(probe)], check=True, timeout=18)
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
    if profile is None:
        front_markers, rear_markers = (stereo_markers(pcm, lane) for lane in (0, 2))
        deltas = [r.onset_ms - f.onset_ms for f, r in zip(front_markers, rear_markers)]
        if any(deltas):
            raise ValueError(f"Simultaneous test lanes differ: {deltas}")
        return deltas
    if dual_step is not None:
        result = measure_dual(pcm)
        measured = result["observed_front_delay_step_ms"]
        if abs(measured - dual_step) > 20:
            raise ValueError(f"Front delay step {dual_step} ms gave {measured} ms: {result}")
        boost = result["observed_rear_gain_step_db"]
        if abs(boost - 6) > 1.5:
            raise ValueError(f"Rear +6 dB trim gave {boost} dB relative to front: {result}")
        return dict(report(log.read_text()), **result)
    return dict(report(log.read_text()), virtual_monitor_arrivals=bt_probe.measure(paired))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe")
    parser.add_argument("--profile", choices=["both", "standard", "bluetooth", "stable"])
    parser.add_argument("--rear", default="h3_rear", help="null sink used by the music test")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--recordings", type=Path, help="retain the raw monitor recordings and WASAPI log for each trial")
    parser.add_argument("--reverse", action="store_true", help="measure Bluetooth first")
    parser.add_argument("--arrival", action="store_true", help="measure arrivals on one four-channel bus")
    parser.add_argument("--dual-sync", action="store_true", help="capture a third endpoint, render front/rear, change front delay by 120 ms live")
    parser.add_argument("--device-loss", action="store_true",
                        help="remove each pinned virtual endpoint after pausing its source player (default profile: stable)")
    parser.add_argument("--front-rate", type=int, choices=[44100, 48000], default=48000,
                        help="front endpoint rate on the four-channel test bus")
    args = parser.parse_args()
    if args.rear == "h3_front":
        parser.error("The two test monitors must be different")
    if args.device_loss and (args.arrival or args.dual_sync):
        parser.error("--device-loss uses independent removable endpoints")
    null_endpoint("h3_front")
    null_endpoint(args.rear)
    profile = args.profile or ("stable" if args.device_loss else "both")
    profiles = ["standard", "bluetooth"] if profile == "both" else [profile]
    if args.reverse:
        profiles.reverse()
    with (nullcontext(args.recordings) if args.recordings else TemporaryDirectory()) as directory:
        tmp = Path(directory)
        tmp.mkdir(parents=True, exist_ok=True)
        if args.device_loss:
            rows = []
            for p in profiles:
                for role in ("source", "front", "rear"):
                    row = device_loss_trial(tmp / p / role, args.exe, role, p)
                    rows.append(row)
                    print(f"{p} / {role}: {row['host_unload_request_to_stop_observed_ms']} ms", flush=True)
        elif args.arrival or args.dual_sync:
            with paired_sinks(args.front_rate) as endpoints:
                zero = arrival_trial(tmp, args.exe, *endpoints)
                rows = []
                for p in profiles:
                    trial = tmp / p
                    trial.mkdir(exist_ok=True)
                    row = dict(arrival_trial(trial, args.exe, *endpoints, p, 120 if args.dual_sync else None),
                               same_bus_check_ms=zero)
                    if args.dual_sync and p != "standard" and row["front_rate"] != args.front_rate:
                        raise ValueError(f"Requested {args.front_rate} Hz front test, WASAPI opened {row['front_rate']} Hz")
                    rows.append(row)
                    print(f"{p}: {row['virtual_monitor_arrivals']['per_marker_ms']}", flush=True)
        else:
            rows = [music_trial(tmp, args.exe, p, args.rear) for p in profiles]
    data = json.dumps(rows, indent=2)
    print(data)
    if args.json:
        args.json.write_text(data + "\n")
