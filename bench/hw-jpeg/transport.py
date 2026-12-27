"""Measure IPC with zero decode work. Does not measure CUDA or EffectCraft."""
import io
import socket
import subprocess
import sys
from statistics import median
from time import perf_counter_ns

from nvjpeg import HEADER, serve


class Blank:
    def __init__(self):
        self.buffer = bytes(3840 * 2160 * 3)

    def decode(self, data, w, h):
        return memoryview(self.buffer)[:w * h * 3]


def sample(stream, data, w, h):
    start = perf_counter_ns()
    stream.write(HEADER.pack(len(data), w, h))
    stream.write(data)
    stream.flush()
    if stream.read(1) != b"\x01" or len(stream.read(w * h * 3)) != w * h * 3:
        raise RuntimeError("short response")
    return (perf_counter_ns() - start) / 1e6


def measure():
    from PIL import Image
    client, server = socket.socketpair()
    with client, subprocess.Popen([sys.executable, "-B", __file__, "worker"],
                                  stdin=server, stdout=server) as child:
        server.close()
        with client.makefile("rwb") as stream:
            for w, h in [(1280, 800), (1920, 1080), (3840, 2160)]:
                for pattern in ("flat", "noise"):
                    image = (Image.new("RGB", (w, h), "red") if pattern == "flat"
                             else Image.effect_noise((w, h), 70).convert("RGB"))
                    for subsampling in (0, 2):
                        buf = io.BytesIO()
                        image.save(buf, "JPEG", quality=90, subsampling=subsampling)
                        data = buf.getvalue()
                        sample(stream, data, w, h)
                        ipc, cpu = [], []
                        for _ in range(7):
                            ipc.append(sample(stream, data, w, h))
                            start = perf_counter_ns()
                            Image.open(io.BytesIO(data)).load()
                            cpu.append((perf_counter_ns() - start) / 1e6)
                        print(w, h, pattern, subsampling, len(data),
                              round(median(ipc), 3), round(median(cpu), 3))
        client.shutdown(socket.SHUT_WR)
        if child.wait():
            raise RuntimeError("worker failed")


if __name__ == "__main__":
    if sys.argv[1:] == ["worker"]:
        serve(Blank(), sys.stdin.buffer, sys.stdout.buffer)
    else:
        measure()
