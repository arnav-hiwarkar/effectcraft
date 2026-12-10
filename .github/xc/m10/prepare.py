#!/usr/bin/env python3
"""Fork-only cell M10, Linux side: make the roll / no-roll variants of each run's export and decode
them with ffmpeg (CI oracle only; never shipped).

Usage: prepare.py <m10 dir>   (holds run1/, run2/, each with clicks.mp4 + expected.json)

Per run dir it writes:
  roll.mp4    the export with an AAC `roll` group (-1) over every audio sample: the export itself
              when it has one, else the export with the group appended to the audio `stbl`
              (the same 54 bytes craft-media's Mp4Writer writes, ISO/IEC 14496-12 sgpd v1 + sbgp v0)
  noroll.mp4  the export without it: a `roll` sgpd/sbgp renamed to `free` (sizes and offsets kept),
              or the export itself when it has none
  <variant>.ffmpeg.f32   interleaved stereo float32 at 48 kHz, decoded by ffmpeg, starting at the
              audio stream's start time (recorded in expected.json as ffmpeg_start_frames so the
              analysis puts the oracle on the movie timeline too)
"""
import json
import struct
import subprocess
import sys
from pathlib import Path

CONTAINERS = {b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts", b"dinf"}


def boxes(buf, start, end):
    """(type, start, header, size) for each box in buf[start:end]."""
    out = []
    o = start
    while o + 8 <= end:
        size, kind = struct.unpack(">I4s", buf[o:o + 8])
        header = 8
        if size == 1:
            size = struct.unpack(">Q", buf[o + 8:o + 16])[0]
            header = 16
        elif size == 0:
            size = end - o
        assert size >= header and o + size <= end, f"bad box {kind} at {o}"
        out.append((kind, o, header, size))
        o += size
    return out


def find(buf, start, end, kind):
    return [b for b in boxes(buf, start, end) if b[0] == kind]


def audio_trak(buf, moov):
    _, o, h, s = moov
    for trak in find(buf, o + h, o + s, b"trak"):
        _, to, th, ts = trak
        mdia = find(buf, to + th, to + ts, b"mdia")[0]
        _, mo, mh, ms = mdia
        hdlr = find(buf, mo + mh, mo + ms, b"hdlr")[0]
        if buf[hdlr[1] + hdlr[2] + 8:hdlr[1] + hdlr[2] + 12] == b"soun":
            minf = find(buf, mo + mh, mo + ms, b"minf")[0]
            stbl = find(buf, minf[1] + minf[2], minf[1] + minf[3], b"stbl")[0]
            return [trak, mdia, minf, stbl]
    raise SystemExit("no audio track")


def roll_boxes(buf, stbl):
    _, o, h, s = stbl
    return [b for b in boxes(buf, o + h, o + s) if b[0] in (b"sgpd", b"sbgp") and buf[b[1] + b[2] + 4:b[1] + b[2] + 8] == b"roll"]


def without_roll(buf):
    buf = bytearray(buf)
    moov = find(buf, 0, len(buf), b"moov")[0]
    for _, o, _, _ in roll_boxes(buf, audio_trak(buf, moov)[3]):
        buf[o + 4:o + 8] = b"free"
    return bytes(buf)


def with_roll(buf):
    moov = find(buf, 0, len(buf), b"moov")[0]
    path = audio_trak(buf, moov)
    stbl = path[3]
    if roll_boxes(buf, stbl):
        return buf
    _, so, sh, ss = stbl
    stsz = find(buf, so + sh, so + ss, b"stsz")[0]
    count = struct.unpack(">I", buf[stsz[1] + stsz[2] + 8:stsz[1] + stsz[2] + 12])[0]
    add = (struct.pack(">I4sI4sIIh", 26, b"sgpd", 1 << 24, b"roll", 2, 1, -1)
           + struct.pack(">I4sI4sIII", 28, b"sbgp", 0, b"roll", 1, count, 1))
    assert len(add) == 54
    out = bytearray(buf)
    insert_at = so + ss
    # Grow every box on the path (moov ... stbl); only 32-bit sizes appear in these exports.
    for _, o, h, _ in [moov] + path:
        assert h == 8, "64-bit box size"
        size = struct.unpack(">I", out[o:o + 4])[0]
        out[o:o + 4] = struct.pack(">I", size + len(add))
    out[insert_at:insert_at] = add
    # Chunk offsets past the insertion point move with it (moov before mdat).
    mdat = find(buf, 0, len(buf), b"mdat")
    if mdat and mdat[0][1] > moov[1]:
        moov2 = find(out, 0, len(out), b"moov")[0]
        for trak in find(out, moov2[1] + 8, moov2[1] + moov2[3], b"trak"):
            stack = [trak]
            while stack:
                kind, o, h, s = stack.pop()
                if kind in CONTAINERS:
                    stack += boxes(out, o + h, o + s)
                elif kind in (b"stco", b"co64"):
                    n = struct.unpack(">I", out[o + h + 4:o + h + 8])[0]
                    w = 4 if kind == b"stco" else 8
                    fmt = ">I" if w == 4 else ">Q"
                    for i in range(n):
                        p = o + h + 8 + i * w
                        out[p:p + w] = struct.pack(fmt, struct.unpack(fmt, out[p:p + w])[0] + len(add))
    return bytes(out)


def ffmpeg_decode(src, dst):
    with open(dst, "wb") as f:
        subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(src), "-map", "0:a:0",
                        "-f", "f32le", "-ac", "2", "-ar", "48000", "-"], stdout=f, check=True)


def ffmpeg_start_frames(src):
    """The audio stream's start time in frames, or None when ffprobe cannot say (the analysis
    then counts the decode as incomplete)."""
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=start_time",
                          "-of", "csv=p=0", str(src)], capture_output=True, text=True, check=True).stdout.strip()
    try:
        return round(float(out) * 48_000)
    except ValueError:
        return None


def main():
    root = Path(sys.argv[1])
    for run in sorted(p for p in root.iterdir() if p.is_dir() and p.name.startswith("run")):
        src = (run / "clicks.mp4").read_bytes()
        exp = json.loads((run / "expected.json").read_text())
        (run / "roll.mp4").write_bytes(with_roll(src))
        (run / "noroll.mp4").write_bytes(without_roll(src))
        exp["export_has_roll"] = bool(roll_boxes(src, audio_trak(src, find(src, 0, len(src), b"moov")[0])[3]))
        exp["ffmpeg_start_frames"] = {}
        for v in ("roll", "noroll"):
            ffmpeg_decode(run / f"{v}.mp4", run / f"{v}.ffmpeg.f32")
            exp["ffmpeg_start_frames"][v] = ffmpeg_start_frames(run / f"{v}.mp4")
        (run / "expected.json").write_text(json.dumps(exp) + "\n")
        print(run.name, "export_has_roll", exp["export_has_roll"])


if __name__ == "__main__":
    main()
