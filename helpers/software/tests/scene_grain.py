"""Offline SVT grain comparison. Same executable, pin, scene, target and decoder."""

from pathlib import Path
import math
import subprocess
import sys

from luma_grain import COUNT, FRAME, Y, chart, decode, require


def compare(probe, encoder, pin, kbps, clip=None):
    def encode(mode, signal, raw=None):
        return subprocess.run([probe, encoder, pin, mode, signal, kbps], input=raw,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    refusal = encode("scene", "clean")
    require(refusal.returncode != 0 and b"insufficient scene noise" in refusal.stderr
            and not refusal.stdout, "clean chart failed to decline before dispatch")
    raw = Path(clip).read_bytes() if clip else None
    if raw is not None:
        require(len(raw) == FRAME * COUNT, "wrong I420 input size")
    reference = chart() if raw is None else None
    for mode in ("plain", "grain", "scene"):
        result = encode(mode, "noise" if raw is None else "i420", raw)
        log = result.stderr.decode(errors="replace")
        require(result.returncode == 0, log)
        print(mode, log.strip())
        base = decode(result.stdout, 0)
        display = decode(result.stdout, 1)
        if mode == "plain":
            require(base == display, "plain SVT control synthesized grain")
        if mode == "scene":
            keys = [tuple(map(int, line.split()[1:])) for line in log.splitlines() if line.startswith("key ")]
            require(len(keys) >= 2 and keys[0] == (0, 0), "missing key boundary")
            for index, offset in keys[1:]:
                require(decode(result.stdout[offset:], 1, COUNT - index) == display[index * FRAME:], "restart mismatch")
            require(base != display, "no grain observed in the accepted scene")

        def luma_rms(left, right):
            values = []
            for start in range(0, len(left), FRAME):
                a = left[start:start + Y]
                b = right[start:start + Y]
                values.append(math.sqrt(sum((x - y) ** 2 for x, y in zip(a, b)) / Y))
            return values

        rms = luma_rms(display, base)
        print("synthesis luma RMS range", min(rms), max(rms), "active frames", sum(v > 0 for v in rms))
        if reference is not None:
            error = luma_rms(base, reference)
            print("base error vs clean edge RMS range", min(error), max(error))


if __name__ == "__main__":
    compare(*sys.argv[1:])
