"""Offline SVT grain comparison. Same executable, pin, scene, target and decoder."""

from pathlib import Path
import math
import subprocess
import sys

from luma_grain import COUNT, FRAME, Y, chart, decode, require


def short_grain(probe, encoder, pin, kbps):
    """Exercise the real fixed SVT recipe before, at and just past a key deadline."""
    for bad in ("0", "49", "100001"):
        result = subprocess.run([probe, encoder, pin, "grain", "noise", bad, "1", "8"],
                                capture_output=True)
        require(result.returncode != 0 and not result.stdout and b"decimal kbps" in result.stderr,
                "invalid target was not declined before encode")
    for count, period, signal in [(1, 60, "noise"), (2, 8, "noise"), (8, 8, "clean"), (9, 8, "noise")]:
        result = subprocess.run([probe, encoder, pin, "grain", signal, kbps, str(count), str(period)],
                                capture_output=True)
        log = result.stderr.decode(errors="replace")
        require(result.returncode == 0, log)
        base = decode(result.stdout, 0, count)
        display = decode(result.stdout, 1, count)
        print("short grain", count, period, signal, "active", base != display, log.strip())
        if signal == "clean":
            require(base == display, "unexpected grain on clean chart")
        if count > period:
            require(base != display, "no synthesis on noisy chart crossing a key boundary")
            check_restart(result.stdout, display, log, count)


def check_restart(obus, display, log, count):
    keys = [tuple(map(int, line.split()[1:])) for line in log.splitlines() if line.startswith("key ")]
    require(len(keys) >= 2 and keys[0] == (0, 0), "missing key boundary")
    for index, offset in keys[1:]:
        require(decode(obus[offset:], 1, count - index) == display[index * FRAME:], "restart mismatch")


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
    if raw is None:
        short_grain(probe, encoder, pin, kbps)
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
        if mode == "scene" or (mode == "grain" and raw is None):
            check_restart(result.stdout, display, log, COUNT)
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
