"""Whole-process hardware vs software, one 30 fps 8-bit BT.709 composition."""
import argparse
import json
import math
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time

import numpy as np

from main10_rd import payload, vmaf_scores
from run import digest


def score(movie, args, root):
    w, h = args.size
    n = args.frames
    fields = "width,height,codec_name,pix_fmt,color_space,color_transfer,color_primaries,color_range"
    info = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v", "-of", "json",
        "-show_entries", f"stream={fields},time_base,avg_frame_rate:packet=pts,duration,size,flags",
        movie], timeout=180))
    size = payload(info, n)
    stream, = info["streams"]
    expected = dict(width=w, height=h, codec_name=args.codec, pix_fmt="yuv420p", color_range="tv",
                    color_space="bt709", color_transfer="bt709", color_primaries="bt709")
    if any(stream.get(k) != v for k, v in expected.items()):
        raise ValueError(stream)
    raw = root / "decoded.yuv"
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-threads", "1", "-i", movie,
                    "-map", "0:v:0", "-fps_mode", "passthrough", "-threads", "1", "-pix_fmt",
                    "yuv420p", "-f", "rawvideo", raw], check=True, timeout=600)
    if raw.stat().st_size != n * w * h * 3 // 2:
        raise ValueError("incomplete decode or extra pictures")
    # Accumulate in frame-sized chunks even for UHD.
    pixels = w * h
    errors = np.zeros(3)
    with raw.open("rb") as decoded, args.reference.open("rb") as source:
        for _ in range(n):
            for i, length in enumerate((pixels, pixels // 4, pixels // 4)):
                diff = (np.frombuffer(decoded.read(length), np.uint8).astype(np.int32)
                        - np.frombuffer(source.read(length), np.uint8))
                errors[i] += np.sum(diff * diff, dtype=np.int64)
    if min(errors) <= 0:
        raise ValueError("lossless plane cannot supply finite BD-rate")
    psnr = 10 * np.log10(255 ** 2 * n * pixels * np.array([1, .25, .25]) / errors)
    opts = ["-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", f"{w}x{h}", "-framerate", "30"]
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", *opts, "-i", raw,
                    *opts, "-i", args.reference.resolve(), "-lavfi",
                    "libvmaf=model=version=vmaf_v0.6.1:log_fmt=json:log_path=scores.json:n_threads=1",
                    "-f", "null", "-"], cwd=root, check=True, timeout=900)
    log = root / "scores.json"
    records = json.loads(log.read_text())["frames"]
    quality = [*psnr.tolist(), *vmaf_scores(records, n)]
    decoded_hash = digest(raw)
    raw.unlink()
    log.unlink()
    return dict(video_bytes=size, quality=quality, decoded_sha256=decoded_hash, stream=stream,
                vmaf_frames=[r["metrics"]["vmaf"] for r in records])


def point(rows):
    if len(rows) != 10:
        raise ValueError("need five complete ABBA blocks")
    for key in ("movie_sha256", "encoder", "choice", "probe", "renderer_identity", "frames"):
        if any(row[key] != rows[0][key] for row in rows):
            raise ValueError(f"unstable {key} within one arm and target")
    return round(median(row["wall_us"] for row in rows))


def curves(text):
    result = {}
    fields = ("low", "high", "bd_pct", "peak_pct", "mean_speed", "worst_speed")
    for name, line in zip(("Y", "U", "V", "VMAF", "VMAF-worst-5pct"), text.splitlines(), strict=True):
        metric, *values = line.split()
        row = dict(zip(fields, map(float, values), strict=True))
        if metric != name or not all(map(math.isfinite, row.values())) or row["low"] >= row["high"]:
            raise ValueError("invalid curve")
        result[name] = row
    holds = [name for name, row in result.items()
             if row["bd_pct"] > 2 or row["mean_speed"] < 1.5 or row["worst_speed"] < 1 / 1.05]
    return dict(curves=result, hold=holds, tenfold_across_curves=not holds and
                all(row["worst_speed"] >= 10 for row in result.values()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("software", "hardware", "reducer", "project", "reference", "receipt"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--probe", required=True)
    parser.add_argument("--comp", required=True)
    parser.add_argument("--codec", choices=["h264", "hevc"], required=True)
    parser.add_argument("--size", nargs=2, type=int, required=True)
    parser.add_argument("--frames", type=int, required=True)
    parser.add_argument("--kbps", nargs="+", type=int, required=True)
    args = parser.parse_args()
    w, h = args.size
    if (min(w, h, args.frames, *args.kbps) <= 0 or w % 2 or h % 2 or len(args.kbps) < 4
            or args.kbps != sorted(set(args.kbps)) or args.reference.stat().st_size != w*h*args.frames*3//2):
        parser.error("need even I420 geometry, complete reference and four or more increasing rates")
    helper = Path(args.probe.partition("=")[2])
    if not helper.is_absolute():
        parser.error("expected API-probe=ABSOLUTE_PATH")

    def inputs():
        return {k: digest(path) for k, path in dict(software=args.software, hardware=args.hardware,
                reducer=args.reducer, project=args.project, reference=args.reference, helper=helper).items()}

    hashes = inputs()
    points = []
    renderer = None
    with args.receipt.open("x") as output, tempfile.TemporaryDirectory(dir=args.receipt.resolve().parent) as td:
        root = Path(td)

        def emit(**data):
            print(json.dumps(data, allow_nan=False), file=output, flush=True)

        emit(sha256=hashes, comp=args.comp, codec=args.codec, size=args.size, frames=args.frames,
             kbps=args.kbps, model="vmaf_v0.6.1", clock="fresh-process-wall-us")
        for target in args.kbps:
            runs = {"base": [], "head": []}
            for index, arm in enumerate(("base", "head", "head", "base") * 5):
                movie = root / f"{index}.mp4"
                cmd = ([args.software.resolve(), "--control", "-"] if arm == "base"
                       else [args.hardware.resolve(), "--probe", args.probe])
                cmd += [args.project.resolve(), args.comp, movie, args.codec, str(target)]
                start = time.monotonic_ns()
                receipt = subprocess.check_output(cmd, timeout=3600)
                wall = (time.monotonic_ns() - start) // 1000
                row = json.loads(receipt)
                renderer = renderer or row["renderer_identity"]
                if row["frames"] != args.frames or row["renderer_identity"] != renderer or not renderer or wall <= 0:
                    raise ValueError("invalid frame count, renderer or wall time")
                choices = {"BuiltInDefault"} if arm == "base" else {"LiveProbeAccepted", "PreparedSettingsAccepted"}
                if row["choice"] not in choices or (row["probe"] is None) != (arm == "base") or renderer == "none was needed":
                    raise ValueError("unexpected encoder choice, probe or passthrough")
                row.update(wall_us=wall, movie_sha256=digest(movie), index=index)
                emit(arm=arm, target=target, run=row)
                runs[arm].append(row)
                if index > 1:
                    movie.unlink()
            for arm, rows in runs.items():
                wall = point(rows)
                movie = root / f"{rows[0]['index']}.mp4"
                if digest(movie) != rows[0]["movie_sha256"]:
                    raise ValueError("movie changed before scoring")
                result = score(movie, args, root)
                movie.unlink()
                emit(arm=arm, target=target, median_wall_us=wall, **result)
                points.append(" ".join(map(str, [arm, target, result["video_bytes"], wall, *result["quality"]])))
            if hashes != inputs():
                raise ValueError("inputs changed during sweep")
        report = subprocess.check_output([args.reducer.resolve(), "--wall-us"], text=True,
                                         input="\n".join(points) + "\n", timeout=30)
        summary = curves(report)
        emit(complete=True, **summary)
        print(json.dumps(summary))
        if summary["hold"]:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
