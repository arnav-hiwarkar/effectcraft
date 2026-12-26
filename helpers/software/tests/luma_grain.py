"""Offline paired AV1 test. Supply the built grain_probe, aomenc, its SHA-256 and kbps.

The default source is an original two-tone moving edge. Optional last argument
is a clean 640x360 limited-range 709 I420 clip of exactly 18 frames. Use a
clip with visible midtones throughout. No project files or network access.
"""

from pathlib import Path
import math
import subprocess
import sys

Y = 640 * 360
FRAME = Y * 3 // 2
COUNT = 18


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def decode(obus, grain, frames=COUNT):
    data = subprocess.check_output(
        ["ffmpeg", "-v", "error", "-xerror", "-threads", "1", "-c:v", "libdav1d",
         "-filmgrain", str(grain), "-f", "obu", "-i", "-", "-fps_mode", "passthrough",
         "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"], input=obus)
    require(len(data) == FRAME * frames, "incorrect decoded length")
    return data


def chart():
    return b"".join((bytes([80]) * edge + bytes([176]) * (640 - edge)) * 360
                    + bytes([128]) * (Y // 2) for edge in range(240, 384, 8))


def bake(source, base, display):
    """Transfer only the decoder's synthesis difference, excluding lossy base errors."""
    target = bytearray(source)
    previous = None
    strengths = []
    for start in range(0, len(source), FRAME):
        uv = slice(start + Y, start + FRAME)
        require(display[uv] == base[uv], "unexpected chroma synthesis")
        luma = slice(start, start + Y)
        delta = [a - b for a, b in zip(display[luma], base[luma])]
        power = sum(x * x for x in delta)
        require(power > 0 and delta != previous, "absent or frozen grain")
        strengths.append(math.sqrt(power / Y))
        previous = delta
        target[luma] = bytes(min(235, max(16, v + d)) for v, d in zip(source[luma], delta))
    print("per-frame grain RMS range", min(strengths), max(strengths))
    return bytes(target)


def compare(probe, encoder, pin, kbps, clip=None):
    source = Path(clip).read_bytes() if clip else chart()
    require(len(source) == FRAME * COUNT, "wrong source size")

    def encode(mode, raw):
        result = subprocess.run([probe, encoder, pin, mode, "i420", kbps], input=raw,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        log = result.stderr.decode(errors="replace")
        require(result.returncode == 0, log)
        keys = [tuple(map(int, line.split()[1:])) for line in log.splitlines() if line.startswith("key ")]
        return result.stdout, keys

    plain, _ = encode("aom", source)
    synth, keys = encode("synth", source)
    anchor = decode(plain, 0)
    require(anchor == decode(plain, 1), "unexpected grain on plain control")
    base = decode(synth, 0)
    display = decode(synth, 1)
    require(len(keys) >= 2 and keys[0] == (0, 0), "no restart witness")
    for index, offset in keys[1:]:
        require(decode(synth[offset:], 1, COUNT - index) == display[index * FRAME:], "restart mismatch")
    target = bake(source, base, display)
    baked, _ = encode("aom", target)
    direct = decode(baked, 1)
    require(direct == decode(baked, 0), "unexpected grain on baked control")

    def rms(left, right):
        return math.sqrt(sum((a - b) ** 2 for a, b in zip(left, right)) / len(left))

    print("payload bytes clean/synth/baked", len(plain), len(synth), len(baked))
    print("baked/synth payload ratio", len(baked) / len(synth))
    print("base I420 RMS clean/synth", rms(source, anchor), rms(source, base))
    print("display I420 RMS synth/baked vs common target", rms(display, target), rms(direct, target))


if __name__ == "__main__":
    compare(*sys.argv[1:])
