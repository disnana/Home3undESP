"""Boot the exact IDF flash layout and assert two fail-closed UART outcomes."""
import os
from pathlib import Path
import selectors
import signal
import subprocess
import sys
import time
from tempfile import TemporaryDirectory

root = Path(__file__).resolve().parent
build = root / "build"


def boot(expected, extra=()):
    p = subprocess.Popen(["idf.py", "qemu", "--qemu-extra-args=-nic none", *extra], cwd=root,
                         start_new_session=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    deadline = time.monotonic() + 90
    log = bytearray()
    try:
        with selectors.DefaultSelector() as events:
            events.register(p.stdout, selectors.EVENT_READ)
            while time.monotonic() < deadline and events.select(max(0, deadline - time.monotonic())):
                data = os.read(p.stdout.fileno(), 8192)
                if not data:
                    break
                sys.stdout.buffer.write(data)
                sys.stdout.flush()
                log.extend(data)
                if expected in log or b"SELFTEST FAIL" in log:
                    break
    finally:
        if p.poll() is None:
            os.killpg(p.pid, signal.SIGTERM)
        p.wait(timeout=10)
    if not all(s in log for s in (b"SELFTEST PASS", expected)) or any(
            s in log for s in (b"Guru Meditation", b"SELFTEST FAIL", b"assert failed")):
        sys.exit("ESP32-S3 QEMU boot/self-test failed")


boot(b"UNPROVISIONED MUTED")
with TemporaryDirectory() as directory:
    tmp = Path(directory)
    csv = tmp / "invalid.csv"
    csv.write_text("key,type,encoding,value\nh3,namespace,,\nrole,data,u32,99\n")
    tool = Path(os.environ["IDF_PATH"]) / "components/partition_table/parttool.py"
    info = subprocess.check_output([sys.executable, str(tool), "--quiet", "--partition-table-file",
                                    str(build / "partition_table/partition-table.bin"),
                                    "get_partition_info", "--partition-name", "nvs", "--info",
                                    "offset", "size"], text=True)
    offset, size = info.split()
    image, flash = tmp / "invalid.bin", tmp / "flash.bin"
    subprocess.run([sys.executable, "-m", "esp_idf_nvs_partition_gen", "generate", str(csv),
                    str(image), size], check=True)
    subprocess.run([sys.executable, "-m", "esptool", "--chip", "esp32s3", "merge_bin",
                    "-o", str(flash), "--fill-flash-size", "4MB", "@flash_args",
                    offset, str(image)], cwd=build, check=True)
    boot(b"Invalid local settings; MUTED", ["--flash-file", str(flash)])
