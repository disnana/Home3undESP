"""Generate a per-device NVS partition using the active ESP-IDF environment."""
import argparse
import csv
import getpass
import ipaddress
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


def rows(config, base, password):
    role = {"master": 1, "output": 2}[config["role"]]
    peers = config["peers"]
    if not 1 <= len(peers) <= (2 if role == 1 else 1):
        raise ValueError("invalid peer count")
    gain = config.get("gain_percent", 12)
    mode = {"adaptive": 2, "ms": 1}[config.get("mode", "adaptive")]
    ssid = config["ssid"]
    if not 1 <= len(ssid.encode()) <= 32 or not 8 <= len(password.encode()) <= 63:
        raise ValueError("expected a 1–32 byte SSID and an 8–63 byte WPA passphrase")
    if any(c in ssid + password for c in "\r\n\0"):
        raise ValueError("NUL and multiline credentials are unsupported")
    if type(gain) is not int or not 0 <= gain <= 100:
        raise ValueError("gain_percent must be an integer in 0..100")
    data = [("h3", "namespace", "", ""), ("role", "data", "u32", role),
            ("peers", "data", "u32", len(peers)), ("ssid", "data", "string", ssid),
            ("password", "data", "string", password), ("gain", "data", "u8", gain),
            ("mode", "data", "u8", mode)]
    pins = config["pins"]
    used = set()
    for name in ("bclk", "ws", "data", "mclk"):
        pin = pins.get(name)
        if name == "mclk" and role == 2 and pin is None:
            continue
        if type(pin) is not int or pin not in {1, 2, 4, 5, 6, 7, 8, 9} or pin in used:
            raise ValueError(f"verify and specify a distinct supported GPIO for {name}")
        used.add(pin)
        data.append((name, "data", "i32", pin))
    addresses, keys = set(), set()
    for i, peer in enumerate(peers):
        addr = ipaddress.IPv4Address(peer["ip"])
        path = (base / peer["key_file"]).resolve()
        key = path.read_bytes()
        if addr in addresses or addr.is_multicast or addr.is_unspecified or addr == ipaddress.IPv4Address("255.255.255.255"):
            raise ValueError("each peer needs a distinct IPv4 unicast address")
        if len(key) != 32 or key in keys:
            raise ValueError("each peer needs a distinct 32-byte binary key file")
        addresses.add(addr)
        keys.add(key)
        data.extend([(f"ip{i}", "data", "string", str(addr)), (f"key{i}", "file", "binary", str(path)),
                     (f"bus{i}", "data", "u8", {"ambient": 0, "direct": 1}[peer.get("bus", "ambient")])])
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    config = json.loads(args.config.read_text())
    password = os.environ.get("H3_WIFI_PASSWORD") or getpass.getpass("Wi-Fi passphrase: ")
    entries = rows(config, args.config.parent, password)
    with TemporaryDirectory(dir=args.output.parent) as tmp:
        csv_path, image = Path(tmp) / "settings.csv", Path(tmp) / "nvs.bin"
        with csv_path.open("w", newline="") as f:
            writer = csv.writer(f)
            writer.writerow(("key", "type", "encoding", "value"))
            writer.writerows(entries)
        subprocess.run([sys.executable, "-m", "esp_idf_nvs_partition_gen", "generate",
                        str(csv_path), str(image), "0x6000"], check=True)
        image.chmod(0o600)
        image.replace(args.output)


if __name__ == "__main__":
    main()
