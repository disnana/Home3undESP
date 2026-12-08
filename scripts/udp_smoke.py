"""Exercise two joins on real localhost UDP ports, with a fresh, temporary PSK."""
from array import array
from contextlib import ExitStack
from pathlib import Path
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import wave


def pair(stack):
    for _ in range(100):
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        adjacent = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            adjacent.bind(("127.0.0.1", port + 1))
        except (OSError, OverflowError):
            s.close()
            adjacent.close()
            continue
        stack.enter_context(s)
        stack.enter_context(adjacent)
        return f"127.0.0.1:{port}"
    raise RuntimeError("no available adjacent UDP ports")


def run(exe):
    with ExitStack() as sockets:
        master, node = pair(sockets), pair(sockets)
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        key = root / "peer.key"
        key.write_bytes(secrets.token_bytes(32))
        server = subprocess.Popen([exe, "master", master, "5", node, str(key)])
        try:
            for join in (1, 2):
                out = root / f"{join}.wav"
                subprocess.run([exe, "node", node, "2", master, str(key), str(out)],
                               check=True, timeout=10)
                with wave.open(str(out), "rb") as audio:
                    assert (audio.getframerate(), audio.getnchannels(), audio.getnframes()) == (48000, 2, 96000)
                    pcm = array("h", audio.readframes(96000))
                    if sys.byteorder != "little":
                        pcm.byteswap()
                    peak = max(map(abs, pcm))
                    assert 16 < peak <= 24576, peak
                    print(f"join={join} frames=96000 peak_pcm16={peak}")
            if server.wait(timeout=10):
                raise RuntimeError("master failed")
        finally:
            if server.poll() is None:
                server.terminate()
                server.wait()


if __name__ == "__main__":
    run(os.path.abspath(sys.argv[1]))
