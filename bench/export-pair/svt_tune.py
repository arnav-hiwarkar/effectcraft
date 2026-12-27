"""Paired offline SVT random-access screen on a 30 fps I420 reference."""
import argparse
import json
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import time

from hardware_rd import ORDER, curves, score, timed_movie
from run import digest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "helpers/ffmpeg"))
from encoder_oracle import SVT_TUNES, command, require, run, validate


def verdict(rows):
    regressions = [name for name, row in rows.items() if row["bd_pct"] > 0]
    if regressions:
        return "kill", regressions
    speed = min(row["worst_speed"] for row in rows.values())
    if speed >= 1.2 or (speed >= 1 and rows["VMAF"]["bd_pct"] <= -5):
        return "review", []
    return "hold", ["insufficient speed or rate saving"]


def paired(args, root, report):
    args.width, args.height = args.size
    args.codec, args.fps = "av1", 30
    require(args.reference.stat().st_size == args.width * args.height * args.frames * 3 // 2,
            "wrong reference length")
    tools = dict(base=args.base, head=args.head, reducer=args.reducer, reference=args.reference)
    for name in ("ffmpeg", "ffprobe"):
        program = shutil.which(name)
        require(program, f"missing scoring tool {name}")
        tools[name] = Path(program)
    pins = report["sha256"] = {k: digest(v) for k, v in tools.items()}
    family = SVT_TUNES[args.candidate][1]
    require((pins["base"] == pins["head"]) == (family in ("main", "vmaf")),
            "use the same mainline binary for tune comparisons and distinct builds for forks")
    builds = report["builds"] = {}
    points = report["points"] = []
    lines = []
    for rate in args.rates:
        trials = {}
        for arm in ORDER:
            args.ffmpeg = tools[arm]
            args.recipe = "library-svt8-main" if arm == "base" else args.candidate
            dst = root / f"{arm}.mp4"
            cmd = command(args, "candidate", args.reference, dst, rate)
            start = time.monotonic_ns()
            out, log = run(cmd)
            elapsed = (time.monotonic_ns() - start) / 1000
            version = validate(args, out, log, rate, "candidate")
            require(builds.setdefault(arm, version) == version, "SVT build changed")
            if family in ("main", "vmaf") and len(builds) == 2:
                require(builds["base"] == builds["head"], "mainline version changed")
            fingerprint = digest(dst)
            trial = trials.setdefault(arm, dict(arm=arm, kbps=rate, movie_sha256=fingerprint, wall_us=[]))
            require(trial["movie_sha256"] == fingerprint, "unstable output")
            trial["wall_us"].append(elapsed)
            if len(trial["wall_us"]) == 1:
                dst.rename(root / f"first-{arm}.mp4")
            else:
                dst.unlink()
        for arm, trial in trials.items():
            movie = root / f"first-{arm}.mp4"
            with timed_movie(movie, trial["movie_sha256"]):
                result = score(movie, args, root, None)
            movie.unlink()
            wall = round(median(trial["wall_us"]))
            points.append(dict(**trial, median_us=wall, **result))
            lines.append(" ".join(map(str, [arm, rate, result["video_bytes"], wall, *result["quality"]])))
    summary = subprocess.check_output([args.reducer, "--wall-us"], input="\n".join(lines) + "\n",
                                      text=True, timeout=30)
    report["curves"] = curves(summary)["curves"]
    require(pins == {k: digest(v) for k, v in tools.items()}, "input or tool changed")
    report["status"], report["reasons"] = verdict(report["curves"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ("base", "head", "reference", "reducer"):
        parser.add_argument("--" + field, type=lambda s: Path(s).resolve(strict=True), required=True)
    parser.add_argument("--candidate", choices=sorted(set(SVT_TUNES) - {"library-svt8-main"}), required=True)
    parser.add_argument("--scene", required=True)
    parser.add_argument("--size", type=int, nargs=2, required=True)
    parser.add_argument("--frames", type=int, required=True)
    parser.add_argument("--rates", type=int, nargs="+", required=True)
    args = parser.parse_args()
    if (min(args.size) <= 0 or any(v % 2 for v in args.size) or args.frames <= 0 or
            len(args.rates) < 4 or args.rates != sorted(set(args.rates)) or
            not 50 <= args.rates[0] < args.rates[-1] <= 100000):
        parser.error("need positive even dimensions, frames and four ascending distinct rates in 50..100000")
    report = dict(status="hold", regime="cold-software-encode", scene=args.scene,
                  candidate=args.candidate, size=args.size, frames=args.frames, rates=args.rates)
    try:
        with tempfile.TemporaryDirectory() as work:
            paired(args, Path(work), report)
    except (ValueError, OSError, KeyError, subprocess.SubprocessError) as error:
        report["reasons"] = [str(error)]
    print(json.dumps(report, allow_nan=False))
    return int(report["status"] != "review")


if __name__ == "__main__":
    raise SystemExit(main())
