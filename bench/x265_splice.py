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


def verify_decode(opts, work, parts, video, durations):
    # A decoder starting cold at each splice must reconstruct the same pictures.
    expected = []
    for path, count in parts:
        frames = frame_hashes(work, path)
        require(len(frames) == count, "independent splice picture count changed")
        expected.extend(frames)
    require(frame_hashes(work, video) == expected, "joined decode differs at splice")
    probe = run(work, "ffprobe", "-v", "error", "-select_streams", "v:0",
                "-show_entries", "stream=codec_name,width,height,pix_fmt,time_base,duration_ts:"
                "packet=pts,dts,duration,flags", "-of", "json", video)
    info = json.loads(probe.stdout)
    stream, = info["streams"]
    require((stream["codec_name"], stream["width"], stream["height"], stream["pix_fmt"])
            == ("hevc", opts.width, opts.height, opts.format), "changed geometry or precision")
    if opts.timed:
        verify_clock(info, opts.fps, opts.frames, opts.splice, durations)
        expanded = [h for h, ticks in zip(expected, durations, strict=True) for _ in range(ticks)]
        require(frame_hashes(work, video, ["-vf", f"fps={opts.fps}"]) == expanded,
                "decoded hold boundaries differ at source cadence")


def quality(opts, work, video):
    # The elementary stream has no container clock. Compare by display index after
    # independent count/order checks. Use the source timebase on both inputs.
    playback = f"fps={opts.fps}," if opts.timed else ""
    graph = (f"[0:v]{playback}settb={1 / opts.fps},setpts=N,split[d][dp];"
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
                 "--ctu", "64", "--threaded-me" if opts.threaded_me else "--no-threaded-me",
                 "--no-open-gop", "--no-scenecut",
                 "--keyint", str(keyint), "--repeat-headers", "--aud", "--no-progress",
                 *extra, "--input", source, "--output", path)
    log = result.stdout + result.stderr
    path.with_suffix(".log").write_text(log)
    require(path.stat().st_size and not re.search(
        r"(?im)^.*(?:warning|error).*?(?:ml[- ]|onnx|model|vfr|depth|ctu|threaded.me|qpfile)", log),
        f"empty stream or unsupported configuration, inspect {path.name} log")


def pack_holds(source, packed, count, frame_bytes):
    # Compare every byte, including the low bits of both Main10 chroma planes.
    # Forget the previous picture at each independently decodable boundary.
    durations = []
    previous = None
    for _ in range(count):
        frame = source.read(frame_bytes)
        require(len(frame) == frame_bytes, "truncated hold input")
        if frame == previous:
            durations[-1] += 1
        else:
            packed.write(frame)
            previous = frame
            durations.append(1)
    return durations


def timescale(fps, durations):
    # A final timestamp alone does not specify how long the last picture lasts.
    lines = ["# timescale format v1"]
    for i, ticks in enumerate(durations):
        if i == 0 or ticks != durations[i - 1]:
            lines.append(f"{i} {fps / ticks}")
    return "\n".join(lines) + "\n"


def lookup(values, start=0):
    # Balanced expression to keep the filter parser depth logarithmic.
    if len(values) == 1:
        return str(values[0])
    mid = len(values) // 2
    left = lookup(values[:mid], start)
    right = lookup(values[mid:], start + mid)
    return f"if(lt(N,{start + mid}),{left},{right})"


def mux_clock(work, elementary, fps, durations):
    # Annex B carries no MP4 sample table. Build one from the same exact
    # durations, without asking a demuxer to guess or re-encoding the pictures.
    pts = []
    lengths = []
    now = 0
    for ticks in durations:
        pts.append(now)
        lengths.append(ticks * fps.denominator)
        now += lengths[-1]
    params = (f"setts=ts='{lookup(pts)}':duration='{lookup(lengths)}':"
              f"time_base=1/{fps.numerator}")
    movie = work / "timed.mp4"
    ffmpeg(work, "-i", elementary, "-c:v", "copy", "-bsf:v", params,
           "-video_track_timescale", str(fps.numerator), movie)
    return movie


def verify_clock(info, fps, frames, splice, durations):
    stream, = info["streams"]
    scale = Fraction(stream["time_base"]) * fps
    require(scale > 0 and int(stream["duration_ts"]) * scale == frames,
            "movie length differs from source")
    now = 0
    for packet, ticks in zip(info["packets"], durations, strict=True):
        require(int(packet["pts"]) * scale == int(packet["dts"]) * scale == now
                and int(packet["duration"]) * scale == ticks, "packet clock mismatch")
        require(ticks > 0 and now % splice + ticks <= splice, "hold crosses splice")
        if now % splice == 0:
            require("K" in packet["flags"], "missing splice sync sample")
        now += ticks
    require(now == frames, "incomplete timeline")


def batch_encode(opts, work, video):
    durations = []
    starts = []
    packed = work / "packed.yuv"
    with opts.source.open("rb") as raw, packed.open("xb") as out:
        for offset in range(0, opts.frames, opts.splice):
            starts.append(len(durations))
            count = min(opts.splice, opts.frames - offset)
            durations.extend(pack_holds(raw, out, count, opts.frame_bytes))
    schedule = work / "batch.vfr"
    schedule.write_text(timescale(opts.fps, durations))
    keys = work / "keys.txt"
    keys.write_text("".join(f"{i} I\n" for i in starts))
    encode(opts, work, video, packed, 0, len(durations), opts.splice,
           ["--bframes", "0", "--vfr-file", schedule, "--qpfile", keys])
    packed.unlink()
    return starts, durations


def cut_for_decode(work, video, starts, count):
    # Verification only. Slice on observed elementary packet offsets so a
    # remuxer cannot add headers and mask an invalid random-access point.
    probe = run(work, "ffprobe", "-v", "error", "-show_entries", "packet=pos,flags",
                "-of", "json", video)
    packets = json.loads(probe.stdout)["packets"]
    require(len(packets) == count, "wrong batch packet count")
    require(all("K" in packets[i]["flags"] for i in starts), "non-key batch boundary")
    bounds = [int(packets[i]["pos"]) for i in starts] + [video.stat().st_size]
    require(bounds[0] == 0, "unexpected leading data")
    parts = []
    with video.open("rb") as stream:
        for i, end in enumerate([*starts[1:], count]):
            length = bounds[i + 1] - bounds[i]
            require(length > 0, "invalid batch offsets")
            part = work / f"cut-{i}.hevc"
            with part.open("xb") as out:
                while length:
                    chunk = stream.read(min(length, 1024 * 1024))
                    require(chunk, "truncated batch")
                    out.write(chunk)
                    length -= len(chunk)
            parts.append((part, end - starts[i]))
    return parts


def cold_encode(opts, work, video, candidate):
    parts = []
    extra = []
    if opts.timed:
        # Packet index must equal display index for the explicit MP4 clock.
        extra = ["--bframes", "0"]
    elif candidate:
        extra = ["--ml-ctu-pred", "--ml-model-dir", opts.models]
    group = opts.frames if opts.mode in ("normal", "intra") else opts.splice
    keyint = {"intra": 1, "normal": 250}.get(opts.mode, opts.splice)
    durations = []
    with video.open("xb") as joined, opts.source.open("rb") as raw:
        for offset in range(0, opts.frames, group):
            count = min(group, opts.frames - offset)
            path = work / f"part-{offset}.hevc"
            if opts.mode == "batch" or (opts.mode == "vfr" and candidate):
                packed = work / "packed.yuv"
                with packed.open("wb") as out:
                    runs = pack_holds(raw, out, count, opts.frame_bytes)
                schedule = path.with_suffix(".vfr")
                schedule.write_text(timescale(opts.fps, runs))
                encode(opts, work, path, packed, 0, len(runs), keyint,
                       [*extra, "--vfr-file", schedule])
                packed.unlink()
            else:
                runs = [1] * count
                encode(opts, work, path, opts.source, offset, count, keyint, extra)
            durations.extend(runs)
            with path.open("rb") as stream:
                shutil.copyfileobj(stream, joined)
            parts.append((path, len(runs)))
    return parts, durations


def trial(opts, work, candidate):
    work.mkdir()
    elementary = work / "joined.hevc"
    batched = opts.mode == "batch" and candidate
    begin = time.perf_counter_ns()
    if batched:
        starts, durations = batch_encode(opts, work, elementary)
    else:
        parts, durations = cold_encode(opts, work, elementary, candidate)
    video = mux_clock(work, elementary, opts.fps, durations) if opts.timed else elementary
    elapsed = time.perf_counter_ns() - begin
    if batched:
        parts = cut_for_decode(work, elementary, starts, len(durations))
    verify_decode(opts, work, parts, video, durations)
    return {"wall_ns": elapsed, "bytes": video.stat().st_size,
            "launches": 1 if batched else len(parts),
            "elementary_bytes": elementary.stat().st_size,
            "pictures": sum(count for _, count in parts), **quality(opts, work, video)}


def compare(base, trial):
    drop = max(a - b for a, b in zip(base["vmaf"], trial["vmaf"], strict=True))
    losses = []
    if any(trial[k] * 100 > base[k] * 102 for k in ("bytes", "elementary_bytes")):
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
    parser.add_argument("--mode", choices=["intra", "splice", "normal", "vfr", "batch"],
                        required=True)
    parser.add_argument("--format", choices=["yuv420p", "yuv420p10le"], required=True)
    parser.add_argument("--width", type=int, required=True)
    parser.add_argument("--height", type=int, required=True)
    parser.add_argument("--frames", type=int, required=True)
    parser.add_argument("--fps", type=Fraction, required=True)
    parser.add_argument("--pairs", type=int, default=5)
    parser.add_argument("--splice", type=int, default=16)
    parser.add_argument("--qp", type=int, default=27)
    parser.add_argument("--threaded-me", action="store_true",
                        help="enable threaded motion estimation on both arms for a separate control")
    opts = parser.parse_args()
    opts.source = opts.source.resolve(strict=True)
    opts.out = opts.out.resolve()
    opts.x265 = opts.x265.resolve(strict=True)
    opts.timed = opts.mode in ("vfr", "batch")
    if not opts.timed:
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


def input_digests(opts):
    paths = [opts.source, opts.x265]
    if not opts.timed:
        paths.extend(sorted(opts.models.glob("x265_ctu_pred_qp*.onnx")))
    hashes = {}
    for path in paths:
        with path.open("rb") as source:
            hashes[str(path)] = hashlib.file_digest(source, "sha256").hexdigest()
    return hashes


def main():
    opts = arguments()
    opts.out.mkdir(mode=0o700)
    version = run(opts.out, opts.x265, "--version")
    require(re.search(r"HEVC encoder version 4\.4\b", version.stdout + version.stderr),
            "expected an installed x265 4.4 executable")
    require(re.search(r"\blibvmaf\s", ffmpeg(opts.out, "-filters").stdout),
            "FFmpeg with libvmaf is required")
    hashes = input_digests(opts)
    manifest = dict(vars(opts), sha256=hashes, version=version.stdout + version.stderr,
                    ffmpeg=run(opts.out, "ffmpeg", "-version").stdout,
                    ffprobe=run(opts.out, "ffprobe", "-version").stdout)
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
    require(input_digests(opts) == hashes, "source, helper or model files changed")
    speed = median(r["speedup"] for r in results)
    verdict = "review player seeks" if opts.timed else "review ML logs"
    if speed < 1.2 or any(r["reject"] for r in results):
        verdict = "reject"
    report = {"scene": opts.scene, "mode": opts.mode, "pairs": results,
              "median_speedup": speed, "screen": verdict}
    text = json.dumps(report, allow_nan=False, indent=2)
    (opts.out / "report.json").write_text(text)
    print(text)


if __name__ == "__main__":
    main()
