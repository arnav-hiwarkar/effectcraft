"""H100. Compare one continuous HEVC session with concurrent closed scenes."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from fractions import Fraction
import json
from pathlib import Path
import shutil
from statistics import mean, median
import subprocess
import tempfile
import time

from hardware_rd import ORDER, curves, score, timed_movie
from run import digest


def plan(frames, cuts, workers):
    edges = [0, *cuts, frames]
    if (workers not in (2, 3) or len(cuts) < workers - 1
            or any(type(x) is not int for x in edges) or edges != sorted(set(edges))):
        raise ValueError("need ordered interior cuts and at least one scene per worker")
    return [(a, b - a) for a, b in zip(edges, edges[1:])]


def command(args, rate, start, count, cuts, path):
    w, h = args.size
    # Integer frame indices avoid rounding a 30 Hz timestamp at a cut.
    force = ["-force_key_frames", "expr:" + "+".join(f"eq(n,{x})" for x in cuts)] if cuts else []
    return ["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-f", "rawvideo",
            "-pixel_format", "yuv420p", "-video_size", f"{w}x{h}", "-framerate", "30",
            "-skip_initial_bytes", str(start * w * h * 3 // 2), "-i", args.reference,
            "-frames:v", str(count), "-c:v", "hevc_nvenc", "-gpu", "0", "-preset", "p4",
            "-split_encode_mode", "disabled", "-rc", "vbr", "-b:v", f"{rate}k",
            "-rc-lookahead", "0", "-no-scenecut", "1", "-bf", "0", "-g", "120",
            "-forced-idr", "1", *force, "-color_range", "tv", "-colorspace", "bt709",
            "-color_primaries", "bt709", "-color_trc", "bt709", "-f", "hevc", path]


def trial(args, rate, arm, scenes, root):
    start_ns = time.perf_counter_ns()
    pieces = scenes if arm == "head" else [(0, args.frames)]
    paths = [root / f"{i}.hevc" for i in range(len(pieces))]

    def encode(i):
        start, length = pieces[i]
        cuts = args.cuts if arm == "base" else []
        subprocess.run(command(args, rate, start, length, cuts, paths[i]), check=True, timeout=1800)

    if arm == "base":
        encode(0)
        stream = paths[0]
    else:
        # Start long shots first to limit stragglers, join in presentation order.
        with ThreadPoolExecutor(args.workers) as pool:
            list(pool.map(encode, sorted(range(len(pieces)), key=lambda i: -pieces[i][1])))
        stream = root / "joined.hevc"
        with stream.open("xb") as output:
            for path in paths:
                with path.open("rb") as source:
                    shutil.copyfileobj(source, output)
    movie = root / "movie.mp4"
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-r", "30",
                    "-f", "hevc", "-i", stream, "-c", "copy", movie], check=True, timeout=600)
    elapsed = (time.perf_counter_ns() - start_ns) // 1000
    packets = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-show_entries", "packet=flags", "-of", "json", movie],
        timeout=120))["packets"]
    sync = [i for i, packet in enumerate(packets) if "K" in packet["flags"]]
    if len(packets) != args.frames or not {0, *args.cuts}.issubset(sync):
        raise ValueError("missing frames or non-sync scene start")
    return elapsed, movie, digest(stream), sync


def scene_scores(probe, scenes, sync, result):
    stream, = probe["streams"]
    step = Fraction(stream["time_base"]) * 30
    records = probe["packets_and_frames"]
    packets = [row for row in records if row["type"] == "packet"]
    frames = [row for row in records if row["type"] == "frame"]
    count = sum(length for _, length in scenes)
    vmaf, errors = result["vmaf_frames"], result["luma_sse"]
    if step <= 0 or any(len(rows) != count for rows in (packets, frames, vmaf, errors)):
        raise ValueError("incomplete scene evidence")
    keys = set(sync)
    sizes = []
    for i, (packet, frame) in enumerate(zip(packets, frames, strict=True)):
        # B pictures are disabled. Sorting packets here could attach a cut
        # to the wrong displayed picture while preserving the total bytes.
        if packet["pts"] * step != i or frame["pts"] * step != i:
            raise ValueError("packet or decoded frame out of presentation order")
        if ("K" in packet["flags"]) != (i in keys) or frame["key_frame"] != (i in keys):
            raise ValueError("decoded keyframe differs from timed sync schedule")
        sizes.append(int(packet["size"]))
    if min(sizes) <= 0 or sum(sizes) != result["video_bytes"]:
        raise ValueError("scene payload differs from scored movie")
    rows = []
    for start, length in scenes:
        end = start + length
        rows.append(dict(start=start, end_exclusive=end, video_bytes=sum(sizes[start:end]),
                         mean_vmaf=mean(vmaf[start:end]), luma_sse=sum(errors[start:end]),
                         first_vmaf=vmaf[start], last_vmaf=vmaf[end - 1]))
    return rows


def scored_movie(movie, args, root, scenes, sync, expected):
    with timed_movie(movie, expected):
        probe = json.loads(subprocess.check_output([
            "ffprobe", "-v", "error", "-threads", "1", "-select_streams", "v:0", "-show_entries",
            "stream=time_base:packet=pts,size,flags:frame=pts,key_frame", "-of", "json", movie], timeout=600))
        result = score(movie, args, root, None)
    return dict(**result, movie_sha256=expected, scenes=scene_scores(probe, scenes, sync, result))


def verdict(times, metrics):
    slow = [rate for rate, (base, head) in times.items() if base * 10 < head * 13]
    loss = [name for name, row in metrics.items() if row["bd_pct"] > 0]
    slow_at_quality = [name for name, row in metrics.items() if min(row["mean_speed"], row["worst_speed"]) < 1.30]
    return dict(slow_kbps=slow, slow_at_quality=slow_at_quality, bd_loss=loss,
                verdict="kill" if slow or slow_at_quality or loss else "candidate")


def measure(args, scenes, emit):
    points, times = [], {}
    for rate in args.kbps:
        samples = {"base": [], "head": []}
        hashes = {}
        expected_sync = None
        with tempfile.TemporaryDirectory(dir=args.receipt.parent) as scratch:
            root = Path(scratch)
            for arm in ORDER:
                with tempfile.TemporaryDirectory(dir=root) as run:
                    wall, movie, fingerprint, sync = trial(args, rate, arm, scenes, Path(run))
                    movie_hash = digest(movie)
                    emit(target=rate, arm=arm, wall_us=wall, hevc_sha256=fingerprint,
                         movie_sha256=movie_hash, sync=sync)
                    if expected_sync is None:
                        expected_sync = sync
                    elif sync != expected_sync:
                        raise ValueError("unmatched keyframe schedule")
                    identity = fingerprint, movie_hash
                    if hashes.setdefault(arm, identity) != identity:
                        raise ValueError("unstable bitstream across repeats")
                    if not samples[arm]:
                        movie.rename(root / f"{arm}.mp4")
                    samples[arm].append(wall)
            times[rate] = [median(values) for values in samples.values()]
            for arm, values in samples.items():
                result = scored_movie(root / f"{arm}.mp4", args, root, scenes, expected_sync, hashes[arm][1])
                wall = round(median(values))
                emit(target=rate, arm=arm, median_wall_us=wall, **result)
                points.append(" ".join(map(str, [arm, rate, result["video_bytes"], wall, *result["quality"]])))
    report = subprocess.check_output([args.reducer.resolve(), "--wall-us"], text=True,
                                     input="\n".join(points) + "\n", timeout=30)
    metrics = curves(report)["curves"]
    return dict(curves=metrics, speed={r: b / h for r, (b, h) in times.items()}, **verdict(times, metrics))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("reducer", type=Path)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--size", nargs=2, type=int, required=True)
    parser.add_argument("--cuts", nargs="+", type=int, required=True)
    parser.add_argument("--kbps", nargs="+", type=int, required=True)
    parser.add_argument("--workers", type=int, choices=(2, 3), default=2)
    parser.add_argument("--case", required=True)
    args = parser.parse_args()
    w, h = args.size
    if (min(w, h, *args.kbps) <= 0 or w % 2 or h % 2 or len(args.kbps) < 4
            or args.kbps != sorted(set(args.kbps))):
        parser.error("need positive even dimensions and four or more increasing rates")
    args.codec = "hevc"
    args.frames, remainder = divmod(args.reference.stat().st_size, w * h * 3 // 2)
    if remainder:
        parser.error("partial I420 frame")
    scenes = plan(args.frames, args.cuts, args.workers)
    with args.receipt.open("x") as receipt:
        def emit(**row):
            print(json.dumps(row, allow_nan=False), file=receipt, flush=True)

        tools = [args.reference, args.reducer, Path(shutil.which("ffmpeg")), Path(shutil.which("ffprobe"))]
        identities = list(map(digest, tools))
        emit(case=args.case, size=args.size, frames=args.frames, cuts=args.cuts, workers=args.workers,
             regime="HW/fresh-process/pre-rendered", kbps=args.kbps, reference_sha256=identities[0],
             reducer_sha256=identities[1], ffmpeg_sha256=identities[2], ffprobe_sha256=identities[3],
             ideal_speed_bound=min(args.workers, args.frames / max(n for _, n in scenes)))
        summary = measure(args, scenes, emit)
        if identities != list(map(digest, tools)):
            raise ValueError("reference or tool changed")
        emit(complete=True, **summary)
        print(json.dumps(summary))


if __name__ == "__main__":
    main()
