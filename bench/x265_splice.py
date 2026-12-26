"""Offline x265 4.4 paired experiments. See x265_splice.md for the input contract."""

import argparse
from fractions import Fraction
import hashlib
import json
import math
from pathlib import Path
import re
import shutil
from statistics import median, fmean
import subprocess
import time


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(work, *args):
    result = subprocess.run(args, cwd=work, stdin=subprocess.DEVNULL, capture_output=True,
                            timeout=600, text=True, errors="replace")
    if result.returncode:
        raise ValueError(f"{args[0]} exited {result.returncode}: {result.stderr[-1500:]}")
    return result


def ffmpeg(work, *args, level="error"):
    return run(work, "ffmpeg", "-nostdin", "-xerror", "-v", level, *args)


def frame_hashes(work, path, filters=()):
    result = ffmpeg(work, "-err_detect", "explode", "-i", path, *filters,
                    "-fps_mode", "passthrough", "-f", "framehash", "-")
    hashes = [line.split(",")[-1].strip() for line in result.stdout.splitlines()
              if line and not line.startswith("#")]
    require(hashes and all(re.fullmatch("[0-9a-f]{64}", h) for h in hashes),
            "missing decoded frames")
    return hashes


def verify_decode(work, parts, video):
    # A decoder starting cold at each splice must reconstruct the same pictures.
    expected = []
    for path, count in parts:
        frames = frame_hashes(work, path)
        require(len(frames) == count, "independent splice picture count changed")
        expected.extend(frames)
    require(frame_hashes(work, video) == expected, "joined decode differs at splice")


def quality(opts, work, video):
    # The elementary stream has no container clock. Compare by display index after
    # independent count/order checks. Use the source timebase on both inputs.
    graph = (f"[0:v]settb={1 / opts.fps},setpts=N,split[d][dp];"
             "[1:v]split[r][rp];"
             "[d][r]libvmaf=model=version=vmaf_v0.6.1:log_fmt=json:log_path=vmaf.json[v];"
             "[dp][rp]psnr[p]")
    result = ffmpeg(work, "-i", video, "-f", "rawvideo", "-pixel_format", opts.format,
                    "-video_size", opts.size, "-framerate", str(opts.fps), "-i", opts.source,
                    "-filter_complex", graph, "-map", "[v]", "-map", "[p]", "-f", "null", "-",
                    level="info")
    rows = json.loads((work / "vmaf.json").read_text())["frames"]
    require([row["frameNum"] for row in rows] == list(range(opts.frames)),
            "VMAF alignment or frame count changed")
    values = [float(row["metrics"]["vmaf"]) for row in rows]
    require(all(math.isfinite(v) and 0 <= v <= 100 for v in values), "invalid VMAF")
    match = re.search(r"PSNR y:(\S+) u:(\S+) v:(\S+)", result.stderr)
    require(match, "missing plane PSNR")
    planes = [float(v) for v in match.groups()]
    require(all(math.isfinite(v) or v == math.inf for v in planes), "invalid PSNR")
    return {"mean_vmaf": fmean(values), "vmaf": values,
            "psnr_yuv": ["inf" if math.isinf(p) else p for p in planes]}


def encode(opts, work, path, source, start, frames, keyint, extra):
    result = run(work, opts.x265, "--preset", "medium", "--qp", str(opts.qp),
                 "--input-res", opts.size, "--input-csp", "i420",
                 "--input-depth", opts.depth, "--output-depth", opts.depth,
                 "--fps", str(opts.fps), "--seek", str(start), "--frames", str(frames),
                 "--ctu", "64", "--no-threaded-me", "--no-open-gop", "--no-scenecut",
                 "--keyint", str(keyint), "--repeat-headers", "--aud", "--no-progress",
                 *extra, "--input", source, "--output", path)
    log = result.stdout + result.stderr
    path.with_suffix(".log").write_text(log)
    require(path.stat().st_size and not re.search(
        r"(?im)^.*(?:warning|error).*?(?:ml[- ]|onnx|model|vfr|depth|ctu).*?$", log),
        f"empty stream or unsupported configuration, inspect {path.name} log")


def trial(opts, work, candidate):
    work.mkdir()
    parts = []
    extra = []
    if candidate:
        extra = ["--ml-ctu-pred", "--ml-model-dir", opts.models]
    group = opts.splice if opts.mode == "splice" else opts.frames
    keyint = {"intra": 1, "splice": opts.splice, "normal": 250}[opts.mode]
    video = work / "joined.hevc"
    begin = time.perf_counter_ns()
    with video.open("xb") as joined:
        for offset in range(0, opts.frames, group):
            count = min(group, opts.frames - offset)
            path = work / f"part-{offset}.hevc"
            encode(opts, work, path, opts.source, offset, count, keyint, extra)
            with path.open("rb") as stream:
                shutil.copyfileobj(stream, joined)
            parts.append((path, count))
    elapsed = time.perf_counter_ns() - begin
    verify_decode(work, parts, video)
    return {"wall_ns": elapsed, "bytes": video.stat().st_size,
            "pictures": sum(count for _, count in parts), **quality(opts, work, video)}


def compare(base, trial):
    drop = max(a - b for a, b in zip(base["vmaf"], trial["vmaf"], strict=True))
    losses = []
    if trial["bytes"] * 100 > base["bytes"] * 102:
        losses.append("size")
    if base["mean_vmaf"] - trial["mean_vmaf"] > 0.1 or drop > 1:
        losses.append("VMAF")
    if any(float(a) > float(b) + 0.1
           for a, b in zip(base["psnr_yuv"], trial["psnr_yuv"], strict=True)):
        losses.append("plane PSNR")
    return {"speedup": base["wall_ns"] / trial["wall_ns"],
            "picture_ratio": base["pictures"] / trial["pictures"],
            "worst_vmaf_drop": drop, "reject": losses}


def arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--x265", type=Path, required=True)
    parser.add_argument("--models", type=Path)
    parser.add_argument("--scene", required=True)
    parser.add_argument("--mode", choices=["intra", "splice", "normal"], required=True)
    parser.add_argument("--format", choices=["yuv420p", "yuv420p10le"], required=True)
    parser.add_argument("--width", type=int, required=True)
    parser.add_argument("--height", type=int, required=True)
    parser.add_argument("--frames", type=int, required=True)
    parser.add_argument("--fps", type=Fraction, required=True)
    parser.add_argument("--pairs", type=int, default=5)
    parser.add_argument("--splice", type=int, default=16)
    parser.add_argument("--qp", type=int, default=27)
    opts = parser.parse_args()
    opts.source = opts.source.resolve(strict=True)
    opts.out = opts.out.resolve()
    opts.x265 = opts.x265.resolve(strict=True)
    require(opts.models, "ML arm requires --models")
    opts.models = opts.models.resolve(strict=True)
    require(any(opts.models.glob("x265_ctu_pred_qp*.onnx")), "missing x265 models")
    require(all(64 <= n <= 8192 and n % 2 == 0 for n in (opts.width, opts.height)),
            "expected even 4:2:0 dimensions in [64,8192]")
    require(1 <= opts.frames <= 600 and 2 <= opts.splice <= 120 and 1 <= opts.pairs <= 20,
            "invalid frame, group or repeat count")
    require(0 <= opts.qp <= 51 and 1 <= opts.fps <= 300 and opts.fps.numerator <= 1000000,
            "invalid QP or frame rate")
    opts.size = f"{opts.width}x{opts.height}"
    opts.depth = "8" if opts.format == "yuv420p" else "10"
    opts.frame_bytes = opts.width * opts.height * 3 // 2 * (1 if opts.depth == "8" else 2)
    require(opts.source.is_file() and opts.source.stat().st_size == opts.frames * opts.frame_bytes,
            "wrong raw input length")
    return opts


def main():
    opts = arguments()
    opts.out.mkdir(mode=0o700)
    version = run(opts.out, opts.x265, "--version")
    require(re.search(r"HEVC encoder version 4\.4\b", version.stdout + version.stderr),
            "expected an installed x265 4.4 executable")
    with opts.source.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    manifest = dict(vars(opts), sha256=digest, version=version.stdout + version.stderr)
    (opts.out / "manifest.json").write_text(json.dumps(manifest, default=str, indent=2))
    results = []
    for i in range(opts.pairs):
        pair = {}
        for candidate in (bool(i % 2), not bool(i % 2)):
            arm = "candidate" if candidate else "base"
            work = opts.out / f"{i}-{arm}"
            pair[arm] = trial(opts, work, candidate)
            (work / "metrics.json").write_text(json.dumps(pair[arm], allow_nan=False))
        results.append(compare(pair["base"], pair["candidate"]))
    with opts.source.open("rb") as source:
        require(hashlib.file_digest(source, "sha256").hexdigest() == digest, "source changed")
    speed = median(r["speedup"] for r in results)
    verdict = "reject" if speed < 1.2 or any(r["reject"] for r in results) else "review ML logs"
    report = {"scene": opts.scene, "mode": opts.mode, "pairs": results,
              "median_speedup": speed, "screen": verdict}
    text = json.dumps(report, allow_nan=False, indent=2)
    (opts.out / "report.json").write_text(text)
    print(text)


if __name__ == "__main__":
    main()
