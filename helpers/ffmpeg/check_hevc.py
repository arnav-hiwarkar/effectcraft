"""Exercise the Linux packed HEVC recipe outside Export. Supply absolute trusted executables."""
import argparse
import hashlib
import json
import os
import re
import struct
import subprocess
from fractions import Fraction

from check_transport import pictures


def recipe(ffmpeg, w, h, fmt, rate, fps, gop, threads):
    output = "yuv420p10le" if fmt in ("p010le", "yuv420p10le") else "yuv420p"
    pool = threads - 1 if threads > 1 else "none"
    options = (f"aud=1:repeat-headers=1:open-gop=0:bframes=0:rc-lookahead=0:scenecut=0:info=0:"
               f"high-tier=0:pools={pool}:frame-threads=1:colorprim=bt709:transfer=bt709:colormatrix=bt709:range=limited")
    return [ffmpeg, *f"""-nostdin -xerror -v error -f rawvideo -pixel_format {fmt} -video_size {w}x{h}
        -framerate {fps} -threads 1 -probesize 32 -analyzeduration 1 -fpsprobesize 0 -filter_threads 1
        -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv -i pipe:0 -map 0:v:0 -fps_mode passthrough -threads {threads} -b:v {rate * 1000} -g {gop}
        -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv
        -c:v libx265 -pix_fmt {output} -preset ultrafast -tune zerolatency -x265-params {options}
        -flush_packets 1 -f hevc pipe:1""".split()]


def sources(w, h, count, ten):
    packed, planar = bytearray(), bytearray()
    for i, (y, u, v) in enumerate(pictures(w, h, count)):
        if ten:
            # Include the two low bits, with distinct chroma on each plane.
            def codes(plane, phase):
                return [4 * x + ((j + phase) % 4) for j, x in enumerate(plane)]
            y, u, v = codes(y, i), codes(u, i + 1), codes(v, i + 2)
        uv = [x for pair in zip(u, v) for x in pair]
        if ten:
            for plane in (y, u, v):
                planar.extend(struct.pack(f"<{len(plane)}H", *plane))
            for plane in (y, uv):
                packed.extend(struct.pack(f"<{len(plane)}H", *(x << 6 for x in plane)))
        else:
            planar.extend(y + u + v)
            packed.extend(y)
            packed.extend(uv)
    return packed, planar


def run(cmd, raw):
    return subprocess.run(cmd, input=raw, stdout=subprocess.PIPE, check=True, timeout=45,
                          cwd="/", env={"LC_ALL": "C"}).stdout


def check(ffmpeg, probe, w, h, count, ten, threads):
    fmt, target = ("p010le", "yuv420p10le") if ten else ("nv12", "yuv420p")
    packed, planar = sources(w, h, count, ten)
    fps, gop = "30000/1001", 8
    def encode(layout, raw):
        return run(recipe(ffmpeg, w, h, layout, 2000, fps, gop, threads), raw)
    data = encode(fmt, packed)
    # A format converter must not round, dither or exchange chroma.
    convert = [ffmpeg, "-v", "error", "-xerror", "-f", "rawvideo", "-pixel_format", fmt, "-video_size",
               f"{w}x{h}", "-i", "pipe:0", "-pix_fmt", target, "-threads", "1", "-f", "rawvideo", "pipe:1"]
    assert run(convert, packed) == planar
    fields = "stream=profile,width,height,pix_fmt,r_frame_rate,color_range,color_space,color_transfer,color_primaries:frame=key_frame,pict_type"
    report = json.loads(run([probe, "-v", "error", "-f", "hevc", "-show_entries", fields, "-of", "json", "pipe:0"], data))
    stream, = report["streams"]
    assert (stream["width"], stream["height"], stream["pix_fmt"], stream["profile"]) == (w, h, target, "Main 10" if ten else "Main")
    assert stream["color_range"] == "tv" and all(stream[k] == "bt709" for k in ("color_space", "color_transfer", "color_primaries"))
    assert Fraction(stream["r_frame_rate"]) == Fraction(fps)
    assert len(report["frames"]) == count
    assert all(f["pict_type"] != "B" and bool(f["key_frame"]) == (i % gop == 0) for i, f in enumerate(report["frames"]))
    # Same delimiter, temporal layer and repeated in-band sets required by the host.
    sets, units = {}, []
    for nal in re.split(rb"\x00\x00(?:\x00)?\x01", data)[1:]:
        kind = nal[0] >> 1
        assert nal[1] == 1 and kind in (0, 1, 19, 20, 32, 33, 34, 35, 39, 40)
        if kind == 35:
            units.append([])
        units[-1].append(kind)
        if 32 <= kind <= 34:
            assert sets.setdefault(kind, nal) == nal
    assert len(units) == count
    for i, unit in enumerate(units):
        assert any(k in (19, 20) for k in unit) == (i % gop == 0)
        if i % gop == 0:
            assert {32, 33, 34}.issubset(unit)
    decode = [ffmpeg, "-v", "error", "-xerror", "-f", "hevc", "-i", "pipe:0", "-fps_mode", "passthrough",
              "-threads", "1", "-pix_fmt", target, "-f", "rawvideo", "pipe:1"]
    raw = run(decode, data)
    assert len(raw) == len(planar) and raw == run(decode, encode(target, planar))
    print(fmt, w, h, count, "frames, planar decode agrees", hashlib.sha256(raw).hexdigest())


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("ffmpeg")
    parser.add_argument("ffprobe")
    args = parser.parse_args()
    if not __debug__ or not all(map(os.path.isabs, (args.ffmpeg, args.ffprobe))):
        parser.error("need assertions and absolute executable paths")
    for depth in (False, True):
        for case in [(64, 64, 1, 1), (322, 182, 35, 2)]:
            check(args.ffmpeg, args.ffprobe, *case[:3], depth, case[3])
