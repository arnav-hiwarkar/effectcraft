"""Diagnostic native Main10 rate curves from the same 30 fps reference16 render."""
import argparse
from fractions import Fraction
import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile

import numpy as np

from main10 import decode, reference, score
from run import digest
from seek import timeline


def vmaf_scores(records, count):
    if len(records) != count or [row["frameNum"] for row in records] != list(range(count)):
        raise ValueError("missing, repeated, or reordered VMAF frames")
    values = [float(row["metrics"]["vmaf"]) for row in records]
    if not all(0 <= v <= 100 for v in values):
        raise ValueError("invalid VMAF value")
    return statistics.mean(values), statistics.mean(sorted(values)[:math.ceil(count / 20)])


def raw_file(path, planes):
    with path.open("xb") as output:
        for frame in zip(*planes, strict=True):
            for plane in frame:
                output.write(plane.astype("<u2").tobytes())


def point(movie, ref, w, h, n, root):
    timeline(movie, n, Fraction(30))
    decoded, stream, hashes = decode(movie, w, h, n)
    packets = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0",
                                       "-show_entries", "packet=size", "-of", "json", movie], timeout=120)
    sizes = [int(p["size"]) for p in json.loads(packets)["packets"]]
    if len(sizes) != n or min(sizes) <= 0:
        raise ValueError("invalid HEVC payload sizes")
    raw_file(root / "dist.yuv", decoded)
    opts = ["-f", "rawvideo", "-pixel_format", "yuv420p10le", "-video_size", f"{w}x{h}", "-framerate", "30"]
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", *opts, "-i", "dist.yuv",
                    *opts, "-i", "reference.yuv", "-lavfi",
                    "libvmaf=model=version=vmaf_v0.6.1:log_fmt=json:log_path=scores.json:n_threads=1",
                    "-f", "null", "-"], check=True, timeout=600, cwd=root)
    records = json.loads((root / "scores.json").read_text())["frames"]
    mean, tail = vmaf_scores(records, n)
    planes = score(decoded, ref)
    values = [planes[k]["psnr_db"] for k in "YUV"] + [mean, tail]
    if "lossless" in values:
        raise ValueError("lossless plane cannot supply finite PSNR for BD-rate")
    (root / "dist.yuv").unlink()
    (root / "scores.json").unlink()
    return dict(movie_sha256=digest(movie), video_bytes=sum(sizes), stream=stream, frames_sha256=hashes,
                psnr=planes, vmaf_frames=[r["metrics"]["vmaf"] for r in records], quality=values)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("reducer", type=Path)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--size", type=int, nargs=2, default=(640, 360))
    parser.add_argument("--frames", type=int, default=6)
    parser.add_argument("--pair", nargs=3, action="append", metavar=("TARGET", "BASE", "HEAD"), required=True)
    args = parser.parse_args()
    w, h = args.size
    targets = [int(pair[0]) for pair in args.pair]
    if min(w, h, args.frames, *targets) <= 0 or w % 2 or h % 2 or len(targets) < 4 or targets != sorted(set(targets)):
        parser.error("expected positive even geometry, positive frames and four or more increasing targets")
    ref, _, source = reference(args.reference, w, h, args.frames)
    rows = []
    with tempfile.TemporaryDirectory(dir=args.receipt.parent) as td, args.receipt.open("x") as receipt:
        root = Path(td)
        raw_file(root / "reference.yuv", ref)
        print(json.dumps(dict(source=source, width=w, height=h, frames=args.frames, model="vmaf_v0.6.1",
                              reducer_sha256=digest(args.reducer), targets=targets)), file=receipt, flush=True)
        for target, base, head in args.pair:
            for arm, path in (("base", base), ("head", head)):
                result = point(Path(path), ref, w, h, args.frames, root)
                print(json.dumps(dict(arm=arm, target=int(target), **result), allow_nan=False), file=receipt, flush=True)
                rows.append(" ".join(map(str, [arm, int(target), result["video_bytes"], *result["quality"]])))
        text = subprocess.check_output([args.reducer.resolve()], input="\n".join(rows) + "\n", text=True, timeout=30)
        print(json.dumps(dict(complete=True, diagnostic=text)), file=receipt)
        print(text, end="")


if __name__ == "__main__":
    main()
