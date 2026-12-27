"""Offline verification of two software-ladder encodes. No codec source or assets."""

import argparse
import json
import math
from pathlib import Path
import re
import statistics
import struct
import subprocess
import sys
import tempfile
import time


def require(condition, message):
    if not condition:
        raise ValueError(message)


def trace(path, requested):
    # Unknown trace formats are inconclusive, never evidence of full width.
    fields = re.compile(r"\b(enable_superres|use_superres|coded_denom|frame_type|show_frame)\b.*= (\d+)\s*$")
    command = ["ffmpeg", "-nostdin", "-hide_banner", "-i", path, "-map", "0:v:0",
               "-c:v", "copy", "-bsf:v", "trace_headers", "-f", "null", "-"]
    packets = []
    with subprocess.Popen(command, stderr=subprocess.PIPE, text=True) as proc:
        for line in proc.stderr:
            if "trace_headers" not in line:
                continue
            if "Packet:" in line:
                packets.append({})
            match = fields.search(line)
            if packets and match:
                key, value = match.groups()
                packets[-1].setdefault(key, []).append(int(value))
        require(proc.wait() == 0, "AV1 syntax trace failed")
    require(len(packets) == len(requested), "trace packet count")
    enabled = None
    for i, (packet, (target, first)) in enumerate(zip(packets, requested)):
        if "enable_superres" in packet:
            require(len(packet["enable_superres"]) == 1, "ambiguous sequence header")
            enabled = packet["enable_superres"][0]
        require(enabled in (0, 1) and packet.get("show_frame") == [1], f"missing header or hidden picture at {i}")
        if first:
            require(packet.get("frame_type") == [0] and "enable_superres" in packet, f"missing sequence key at {i}")
        used = packet.get("use_superres", [])
        require((enabled and used in ([0], [1])) or (not enabled and not used), f"no scale evidence at {i}")
        expected = [target - 9] if target != 8 else []
        require(bool(used == [1]) == bool(expected) and packet.get("coded_denom", []) == expected,
                f"requested denominator {target} not observed at {i}")


def hashes(path):
    # Decoder frame hashes use displayed Y, U and V, independent of container offsets.
    output = subprocess.check_output(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-c:v", "libdav1d",
                                      "-i", path, "-fps_mode", "passthrough", "-pix_fmt", "yuv420p",
                                      "-f", "framehash", "-hash", "sha256", "-"], text=True)
    return [line.rsplit(",", 1)[-1].strip() for line in output.splitlines() if line and not line.startswith("#")]


def verify(path, runs, shape, scratch):
    w, h, num, den, count, *_ = shape
    decoded = hashes(path)
    require(len(decoded) == count, "wrong displayed picture count")
    frames = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_frames",
                                      "-show_entries", "frame=width,height,pix_fmt,pts", "-of", "json", path], text=True)
    pictures = json.loads(frames)["frames"]
    require(len(pictures) == count, "wrong probe frame count")
    for i, picture in enumerate(pictures):
        require((picture["width"], picture["height"], picture["pix_fmt"], picture["pts"]) == (w, h, "yuv420p", i),
                f"geometry, format or timestamp changed at {i}")
    schedule = []
    with path.open("rb") as stream:
        header = stream.read(32)
        require(struct.unpack("<4sHH4sHHIIII", header) == (b"DKIF", 0, 32, b"AV01", w, h, num, den, count, 0), "bad IVF header")
        for start, length, denom in runs:
            require(start == len(schedule) and length > 0 and start + length <= count, "bad run")
            require(denom in (8, 10, 12), "unknown scale")
            part = scratch / "independent.ivf"
            with part.open("wb") as output:
                output.write(header[:24] + struct.pack("<I", length) + header[28:])
                for index in range(length):
                    size, pts = struct.unpack("<IQ", stream.read(12))
                    require(0 < size <= 16 << 20 and pts == start + index, "bad IVF packet")
                    payload = stream.read(size)
                    require(len(payload) == size, "truncated IVF payload")
                    output.write(struct.pack("<IQ", size, index))
                    output.write(payload)
                    schedule.append((denom, index == 0))
            if len(runs) > 1:
                require(hashes(part) == decoded[start:start + length], f"independent decode disagrees at {start}")
        require(len(schedule) == count and not stream.read(1), "incomplete IVF coverage")
    trace(path, schedule)


def quality(path, raw, shape, scratch):
    w, h, num, den, count, *_ = shape
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-c:v", "libdav1d", "-i", path,
                    "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f"{w}x{h}", "-framerate", f"{num}/{den}", "-i", raw,
                    "-lavfi", "libvmaf=model=version=vmaf_v0.6.1:log_fmt=json:log_path=scores.json",
                    "-f", "null", "-"], cwd=scratch, check=True)
    rows = json.loads((scratch / "scores.json").read_text())["frames"]
    require([r["frameNum"] for r in rows] == list(range(count)), "incomplete VMAF coverage")
    scores = [r["metrics"]["vmaf"] for r in rows]
    require(all(map(math.isfinite, scores)), "non-finite VMAF")
    return scores


def boundaries(cuts, count, limit):
    require(len(cuts) < 1024 and count > 0, "bad shot count")
    edges = (0, *cuts, count)
    shots = [(a, b - a) for a, b in zip(edges, edges[1:])]
    require(all(length >= 2 for _, length in shots[:-1]) and shots[-1][1] > 0, "invalid editorial cuts")
    require(not cuts or max(length for _, length in shots) <= limit, "shot exceeds keyframe interval")
    return shots


def schedule(output, screen, control, shots):
    runs, hints = [], []
    for line in output.splitlines():
        tag, first, length, value = line.split("\t")
        start, frames, value = int(first), int(length), int(value)
        if screen:
            require(tag == "classified" and value in (0, 1), "missing classifier receipt")
            hints.append((start, frames, value))
            runs.append((start, frames, 8))
        else:
            require(tag == "requested", "missing requested scale")
            runs.append((start, frames, value))
    require([(start, length) for start, length, _ in runs] == shots, "changed editorial boundaries")
    if control and not screen:
        require(all(denom == 8 for _, _, denom in runs), "wrong reference")
    return runs, hints


def check_quality(loss, seams, text):
    if text:
        require(max(loss) <= 0, "VMAF drop on text")
    require(statistics.mean(loss) <= 2 and all(v <= 2 for v in seams.values()), "VMAF or seam regression")


def compare(directory, binary, program, pin, source, *args, screen=False, text=False, cuts=()):
    shape = tuple(map(int, args))
    shots = boundaries(cuts, shape[4], shape[6])
    options = ["--cuts", ",".join(map(str, cuts))] if cuts else []
    scores, seconds, sizes = {}, {}, {}
    raw = Path(source).resolve()
    control, candidate = ("screen-control", "screen") if screen else ("uniform", "adaptive")
    for mode in (control, candidate):
        path = directory / f"{mode}.ivf"
        start = time.monotonic()
        output = subprocess.check_output([binary, mode, program, pin, raw, path, *args, *options], text=True)
        seconds[mode] = time.monotonic() - start
        sizes[mode] = path.stat().st_size
        runs, hints = schedule(output, screen, mode == control, shots)
        if mode == control:
            baseline = hints
        elif screen:
            require(hints == baseline, "changed classifier or segment boundaries")
            require(any(flag for _, _, flag in hints), "no screen group exercised")
        verify(path, runs, shape, directory)
        scores[mode] = quality(path, raw, shape, directory)
    loss = [a - b for a, b in zip(scores[control], scores[candidate])]
    seams = {i: max(loss[i - 1:i + 1]) for i, _, _ in runs[1:]}
    print(json.dumps(dict(runs=runs, classified=hints, seconds=seconds, bytes=sizes, mean_loss=statistics.mean(loss),
                          worst_frame_loss=max(loss), seam_loss=seams, mixed=len({d for _, _, d in runs}) > 1)))
    check_quality(loss, seams, text)
    require(sizes[candidate] <= 1.05 * sizes[control], "more than 5% output growth")
    if screen:
        print("Single-rate diagnostic only. Run matched VMAF sweeps before claiming speed.", file=sys.stderr)
    elif len({d for _, _, d in runs}) == 1:
        print("No scale transition exercised. This is a control only.", file=sys.stderr)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cuts", type=lambda s: tuple(map(int, s.split(","))), default=(), help="interior output picture positions")
    parser.add_argument("--screen", action="store_true", help="pair screen tuning with its segmented control")
    parser.add_argument("--text", action="store_true", help="reject any frame with a VMAF drop")
    parser.add_argument("inputs", nargs=12, help="binary program pin source width height num den count kbps gop threads")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as root:
        compare(Path(root), *options.inputs, screen=options.screen, text=options.text, cuts=options.cuts)
