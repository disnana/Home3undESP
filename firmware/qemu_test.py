"""Use ESP-IDF's target-specific ROM, eFuse, UART and flash arguments on Linux."""
import os
from pathlib import Path
import selectors
import signal
import subprocess
import sys
import time

root = Path(__file__).resolve().parent
p = subprocess.Popen(["idf.py", "qemu", "--qemu-extra-args=-nic none"], cwd=root,
                     start_new_session=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
deadline = time.monotonic() + 90
log = bytearray()
try:
    with selectors.DefaultSelector() as events:
        events.register(p.stdout, selectors.EVENT_READ)
        while time.monotonic() < deadline and events.select(deadline - time.monotonic()):
            data = os.read(p.stdout.fileno(), 8192)
            if not data:
                break
            sys.stdout.buffer.write(data)
            sys.stdout.flush()
            log.extend(data)
            if b"UNPROVISIONED MUTED" in log or b"SELFTEST FAIL" in log:
                break
finally:
    if p.poll() is None:
        os.killpg(p.pid, signal.SIGTERM)
    p.wait(timeout=10)
if not all(s in log for s in (b"SELFTEST PASS", b"UNPROVISIONED MUTED")) or any(
        s in log for s in (b"Guru Meditation", b"SELFTEST FAIL", b"assert failed")):
    sys.exit("ESP32-S3 QEMU boot/self-test failed")
