"""Pair v0.27.1 with the fork on one real project through the shipped CLI.

Lossless exports settle picture identity first. Speed is reported only when every
frame and timestamp matches and the delivery movie loses neither quality nor size.
Use --validate DIR to recheck saved receipts without launching either build.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
from statistics import median
import subprocess
import sys
import tempfile
import time

from run import digest, job_env, peak_kib, valid_sha256

SSIM_LOSS = 0.0005
SIZE_GROWTH = 1.01


def pictures(movie):
    """Every decoded frame with its timestamps, and the stream time base."""
    out = subprocess.check_output(["ffmpeg", "-v", "error", "-xerror", "-i", movie, "-map", "0:v:0",
                                   "-fps_mode", "passthrough", "-f", "framehash", "-hash", "sha256", "-"], text=True)
    lines = [line for line in out.splitlines() if line.startswith("#tb") or not line.startswith("#")]
    if len(lines) < 2:
        raise ValueError(f"no pictures in {movie}")
    return lines


def ssim(movie, reference):
    # Convert the RGB master the way delivery is tagged, so both arms face the same target.
    graph = "[1:v]scale=out_color_matrix=bt709:out_range=tv,format=yuv420p[r];[0:v]format=yuv420p[m];[m][r]ssim"
    log = subprocess.run(["ffmpeg", "-v", "info", "-nostats", "-i", movie, "-i", reference, "-lavfi", graph, "-f", "null", "-"],
                         check=True, capture_output=True, text=True).stderr
    return float(re.findall(r"All:([0-9.]+)", log)[-1])


def export(cli, args, movie, env):
    """One fresh process, timed from spawn to exit with its own CPU and peak RSS."""
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as log:
        start = time.monotonic()
        child = subprocess.Popen([cli, "render", *args, "--out", movie, "--json"], stdout=out, stderr=log, env=env)
        _, status, usage = os.wait4(child.pid, 0)
        wall = time.monotonic() - start
        child.returncode = os.waitstatus_to_exitcode(status)
        out.seek(0)
        log.seek(0)
        if child.returncode:
            raise RuntimeError(f"{cli} exit {child.returncode}: {log.read().decode(errors='replace')[-1500:]}")
        item, = json.loads(out.read())["rendered"]
    timing = item["timing"]
    keys = ("frames", "reused_frames", "renderer", "encoder", "gpu_fallback_frames", "wall_seconds", "render_seconds", "encode_seconds")
    return dict(process_s=wall, cpu_s=usage.ru_utime + usage.ru_stime, max_rss_kib=peak_kib(usage),
                size=movie.stat().st_size, sha256=digest(movie), timing={k: timing[k] for k in keys if k in timing})


def verdict(rows, lossless, quality, frames, hardware=False):
    """Blockers withhold every ratio, because a fast wrong movie is not a result.

    Hardware encoders may write different bytes each time, so that mode has no
    repeat arm and judges the worst quality and size of all its movies instead.
    """
    arms = {name: [row for row in rows if row["arm"] == name] for name in ("base", "fork", *["repeat"] * (not hardware))}
    blockers = []
    if lossless["base"] != lossless["fork"]:
        pairs = zip(lossless["base"], lossless["fork"])
        first = next((i for i, (a, b) in enumerate(pairs) if a != b), min(map(len, lossless.values())))
        blockers.append(f"WRONG_FRAMES lossless exports first differ at record {first} (0 is the time base)")
    for name, group in arms.items():
        if len({row["sha256"] for row in group}) != 1 and not (hardware and name == "fork"):
            blockers.append(f"{name} movie is not reproducible")
        if any(row["timing"]["frames"] != frames for row in group):
            blockers.append(f"{name} frame count differs from the lossless export")
    if not hardware:
        if any(row["timing"].get("reused_frames") != frames for row in arms["repeat"]):
            blockers.append("repeat did not reuse every frame")
        if {row["sha256"] for row in arms["repeat"]} != {row["sha256"] for row in arms["fork"]}:
            blockers.append("repeat movie differs from the fresh fork movie")
    if any(row["timing"].get("reused_frames") for row in arms["fork"]):
        blockers.append("fresh fork export reused frames")
    if quality["fork"] < quality["base"] - SSIM_LOSS:
        blockers.append("fork delivery quality is lower")
    size = {name: max(row["size"] for row in group) for name, group in arms.items()}
    if size["fork"] > size["base"] * SIZE_GROWTH:
        blockers.append("fork movie is larger")
    result = dict(verdict="HOLD" if blockers else "MEASURED", blockers=blockers, ssim=quality, size=size,
                  max_rss_kib={k: max(row["max_rss_kib"] for row in v) for k, v in arms.items()})
    if not blockers:
        for name in list(arms)[1:]:
            ratios = [b["process_s"] / a["process_s"] for b, a in zip(arms["base"], arms[name], strict=True)]
            result[f"{name}_speedup"] = dict(median=median(ratios), worst=min(ratios), best=max(ratios))
    return result


def timeline(records):
    """Hash the time base, DTS, PTS and duration independently of lossy pixels."""
    stamps = [records[0], *(line.rsplit(",", 2)[0] for line in records[1:])]
    return hashlib.sha256("\n".join(stamps).encode()).hexdigest()


def valid_counters(row, frames):
    timing = row.get("timing")
    if not isinstance(timing, dict):
        return False
    for key in ("size", "max_rss_kib"):
        if type(row.get(key)) is not int or row[key] <= 0:
            return False
    for key in ("process_s", "cpu_s"):
        if type(row.get(key)) not in (float, int) or not 0 < row[key] < math.inf:
            return False
    for key in ("wall_seconds", "render_seconds", "encode_seconds"):
        value = timing.get(key, 0)
        if type(value) not in (float, int) or not 0 <= value < math.inf:
            return False
    # RenderTiming omits zero reuse and fallback counts.
    for key in ("reused_frames", "gpu_fallback_frames"):
        value = timing.get(key, 0)
        if type(value) is not int or not 0 <= value <= frames:
            return False
    return type(timing.get("frames")) is int and timing["frames"] == frames


def validate(manifest, jobs):
    """Rebuild a verdict from the launch manifest and ordered jobs, never result.json."""
    def hold(reason):
        return dict(verdict="HOLD", blockers=[reason])

    if not isinstance(manifest, dict) or manifest.get("pins_verified") is not True:
        return hold("input verification incomplete")
    pairs = manifest.get("pairs")
    encoder = manifest.get("fork_encoder")
    if (type(pairs) is not int or pairs < 1 or not isinstance(encoder, list)
            or encoder[:1] != ["--video-encoder"] or len(encoder) < 2
            or encoder[1] not in ("hardware", "software", "auto")):
        return hold("invalid launch manifest")
    hardware = encoder[1] == "hardware"
    arms = ["base", "fork"] if hardware else ["base", "fork", "repeat"]
    start = 2 if hardware else 3
    if len(jobs) != start + pairs * len(arms):
        return hold("incomplete or extra jobs")
    expected = ["base", "fork"] if hardware else ["base", "fork", "prime"]
    for pair in range(pairs):
        expected.extend(arms[::-1] if pair % 2 else arms)
    if any(not isinstance(job, dict) or job.get("arm") != arm
           for job, arm in zip(jobs, expected)):
        return hold("unexpected job order")

    lossless = {job["arm"]: job.get("pictures") for job in jobs[:2]}
    for records in lossless.values():
        if (not isinstance(records, list) or len(records) < 2 or not isinstance(records[0], str)
                or not re.fullmatch(r"#tb 0: [1-9]\d*/[1-9]\d*", records[0])
                or any(not isinstance(line, str) or not re.fullmatch(
                    r"0, *-?\d+, *-?\d+, *[1-9]\d*, *[1-9]\d*, [0-9a-f]{64}", line)
                       for line in records[1:])):
            return hold("WRONG_FRAMES invalid lossless evidence")
    frames = len(lossless["base"]) - 1
    stamps = timeline(lossless["base"])
    if len(lossless["fork"]) != frames + 1:
        return hold("WRONG_FRAMES lossless frame counts differ")
    for i, job in enumerate(jobs):
        if i >= 2 and job.get("timeline") != stamps:
            return hold(f"WRONG_FRAMES job {i} delivery timestamps or frame count differ")
        if not valid_sha256(job.get("sha256")) or not valid_counters(job, frames):
            return hold(f"invalid digest or counters for job {i}")

    rows = jobs[start:]
    quality = {}
    for row in rows:
        arm = row["arm"]
        if arm == "repeat" or (arm in quality and not (hardware and arm == "fork")):
            continue
        score = row.get("ssim")
        if type(score) not in (float, int) or not -1 <= score <= 1:
            return hold(f"invalid {arm} SSIM")
        quality[arm] = min(score, quality.get(arm, 1.0))
    return verdict(rows, lossless, quality, frames, hardware)


def measure(options):
    cli = {"base": options.base.resolve(strict=True), "fork": options.fork.resolve(strict=True)}
    project = options.project.resolve(strict=True)
    pins = {path: digest(path) for path in (*cli.values(), project, *(m.resolve(strict=True) for m in options.media))}
    # An inherited EFFECTCRAFT_ switch would silently change one arm.
    clean = job_env(options.threads or 1)
    if not options.threads:
        clean.pop("RAYON_NUM_THREADS")
    trial = dict(pair.split("=", 1) for pair in options.fork_env)
    if pins[cli["base"]] == pins[cli["fork"]] and not trial:
        raise ValueError("identical builds need --fork-env to differ")
    env = {"base": clean, "fork": clean | trial}
    common = ["--project", project, "--audio", "off"]
    for name in ("comp", "start", "end"):
        if getattr(options, name) is not None:
            common += [f"--{name}", str(getattr(options, name))]
    common += ["--gpu"] * options.gpu
    delivery = [*common, "--format", "h264", "--bitrate", str(options.bitrate)]
    encoder = ["--video-encoder", options.fork_encoder]
    for helper in options.video_helper:
        encoder += ["--video-helper", helper]
    options.out.mkdir()
    manifest = dict(host=platform.platform(), machine=platform.machine(), cores=os.cpu_count(), load=os.getloadavg(),
                    pins={str(k): v for k, v in pins.items()}, fork_env=trial, delivery=list(map(str, delivery)),
                    fork_encoder=encoder, pairs=options.pairs, regime="fresh process, OS file cache warm, audio off")
    (options.out / "manifest.json").write_text(json.dumps(manifest, indent=2))

    with tempfile.TemporaryDirectory(dir=options.out) as tmp, (options.out / "jobs.jsonl").open("x") as receipts:
        root = Path(tmp)

        jobs = []

        def job(arm, movie, args, score=False):
            side = "base" if arm == "base" else "fork"
            row = dict(arm=arm, output=movie.name, **export(cli[side], args, movie, env[side]))
            records = pictures(movie)
            if movie.suffix == ".mov":
                row["pictures"] = records
            else:
                row["timeline"] = timeline(records)
            if score:
                row["ssim"] = ssim(movie, master["base"])
            jobs.append(row)
            print(json.dumps(row), file=receipts, flush=True)
            print(arm, f"{row['process_s']:.2f}s", row["timing"].get("encoder", ""), flush=True)

        master = {side: root / f"{side}.mov" for side in cli}
        for side, movie in master.items():
            job(side, movie, [*common, "--format", "uncompressed"])
        master["fork"].unlink()

        hardware = options.fork_encoder == "hardware"
        recipe = {"base": delivery, "fork": [*delivery, *encoder]}
        if not hardware:
            recipe["repeat"] = [*recipe["fork"], "--disk-cache", root / "cache"]
            job("prime", root / "prime.mp4", recipe["repeat"])
        for pair in range(options.pairs):
            for arm in list(recipe)[::-1 if pair % 2 else 1]:
                movie = root / f"{arm}.mp4"
                job(arm, movie, recipe[arm], score=(pair == 0 and arm in cli) or (hardware and arm == "fork"))
                movie.unlink()
    for path, expected in pins.items():
        if digest(path) != expected:
            raise ValueError(f"{path} changed during the run")
    manifest["pins_verified"] = True
    (options.out / "manifest.json").write_text(json.dumps(manifest, indent=2))
    result = validate(manifest, jobs)
    (options.out / "result.json").write_text(json.dumps(result, indent=2))
    return result


def run():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    if sys.argv[1:2] == ["--validate"]:
        parser.add_argument("--validate", type=Path, required=True)
        root = parser.parse_args().validate
        manifest = json.loads((root / "manifest.json").read_text())
        jobs = [json.loads(line) for line in (root / "jobs.jsonl").read_text().splitlines()]
        return validate(manifest, jobs)
    parser.add_argument("project", type=Path)
    parser.add_argument("out", type=Path, help="new directory for receipts")
    parser.add_argument("--base", type=Path, required=True, help="effectcraft-cli built from v0.27.1")
    parser.add_argument("--fork", type=Path, required=True, help="effectcraft-cli built from the fork")
    parser.add_argument("--comp")
    parser.add_argument("--start", type=float)
    parser.add_argument("--end", type=float)
    parser.add_argument("--pairs", type=int, default=5)
    parser.add_argument("--bitrate", type=int, default=12000, help="kbps for both arms")
    parser.add_argument("--threads", type=int, help="pin Rayon threads (default: the app's own choice)")
    parser.add_argument("--gpu", action="store_true", help="composite both arms on the GPU")
    parser.add_argument("--fork-encoder", choices=("auto", "software", "hardware"), default="software")
    parser.add_argument("--video-helper", action="append", default=[], metavar="API=PATH")
    parser.add_argument("--fork-env", action="append", default=[], metavar="NAME=VALUE", help="opt-in switch under test")
    parser.add_argument("--media", action="append", default=[], type=Path, help="source file that must not change")
    options = parser.parse_args()
    if options.pairs < 1 or any("=" not in pair for pair in options.fork_env):
        parser.error("need a positive pair count and NAME=VALUE switches")
    return measure(options)


def main():
    result = run()
    print(json.dumps(result, indent=2))
    return int(result["verdict"] != "MEASURED")


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, KeyError, ValueError, RuntimeError, subprocess.CalledProcessError) as exc:
        sys.exit(f"HOLD: {exc}")
