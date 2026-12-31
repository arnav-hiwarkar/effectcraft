"""Rank SVT-AV1 presets, tunes, tiles and parallelism at equal size, on every scene.

Same-CRF comparisons mislead: a faster preset spends different bytes. Each arm
gets its own CRF curve and is compared with the recipe the app requests today
(`offline`) over the quality range both reach. This screens recipes for the
opt-in helper. It changes no default and approves nothing.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import time

COLOUR = "-color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709".split()
# Mirrors Provider::SvtAv1Offline and Provider::SvtAv1P10 in helpers/software.
OFFLINE = {"preset": 10, "pred-struct": 2, "hierarchical-levels": 3, "lookahead": 0, "enable-overlays": 0, "lp": 1}
LIVE = {"preset": 10, "pred-struct": 1, "lookahead": 0, "rc": 2, "enable-tf": 0, "enable-overlays": 0, "lp": 1}
FULL = {"preset": 10, "pred-struct": 2, "lp": 1}  # encoder's own pyramid and lookahead
ARMS = {
    "offline": OFFLINE,
    "live": LIVE,
    "p10-full": FULL,
    **{f"p{p}-full": {**FULL, "preset": p} for p in (4, 6, 8, 12)},
    **{f"p{p}": {**OFFLINE, "preset": p} for p in (6, 8, 12)},
    "p10-vq": {**OFFLINE, "tune": 0},
    "p10-tiles": {**OFFLINE, "tile-columns": 1},
    "p10-lp4": {**OFFLINE, "lp": 4},
    "p10-tiles-lp4": {**OFFLINE, "tile-columns": 1, "lp": 4},
    "p8-full-lp4": {**FULL, "preset": 8, "lp": 4},
}
TITLE = "drawtext=text='EffectCraft 0123':fontsize=h/8:fontcolor=white"
SCENES = {
    "title": f"color=0x102040:s=SIZE:r=30,{TITLE}:x=(w-tw)/2:y=(h-th)/2:alpha='min(1,t)'",
    "moving": f"gradients=s=SIZE:r=30:c0=0x203060:c1=0xd08040:speed=0.01:seed=7,{TITLE}:x='w-t*w/2':y=h/2",
    "cards": f"testsrc2=s=SIZE:r=30,drawbox=c=0x225588:t=fill:enable='lt(mod(t,1),.5)',{TITLE}:x=w/9:y=h/3",
    "bars": "testsrc2=s=SIZE:r=30",
    "fractal": "mandelbrot=s=SIZE:r=30:end_scale=0.05:end_pts=120",
    "grain": "gradients=s=SIZE:r=30:c0=0x303030:c1=0xb0a090:speed=0.02:seed=3,format=yuv420p,noise=c0s=10:c0f=t:c0_seed=5",
    "blur": "testsrc2=s=SIZE:r=30,gblur=sigma=12",
    "cells": "life=s=SIZE:r=30:mold=10:ratio=0.1:seed=9:death_color=0x203050:life_color=0xf0c060,gblur=sigma=1.2",
}


def curve(points, plane):
    """Rising (quality, log bytes) curve. Points another point dominates carry no information."""
    result = []
    for quality, size in sorted((p["quality"][plane], math.log(p["bytes"])) for p in points):
        while result and result[-1][1] >= size:
            result.pop()
        if result and result[-1][0] == quality:
            continue
        result.append((quality, size))
    return result


def at(line, x):
    for (x0, y0), (x1, y1) in zip(line, line[1:]):
        if x0 <= x <= x1:
            return y0 + (y1 - y0) * (x - x0) / (x1 - x0)
    raise ValueError("outside the measured curve")


def compare(base, head, plane):
    """Mean size change at equal quality (percent), and quality gain at equal size (dB)."""
    a, b = curve(base, plane), curve(head, plane)
    def mean_gap(a, b):
        if min(len(a), len(b)) < 2:
            return None
        low, high = max(a[0][0], b[0][0]), min(a[-1][0], b[-1][0])
        # A sliver of overlap says nothing about the rest of the curve.
        if high - low < .3 * min(a[-1][0] - a[0][0], b[-1][0] - b[0][0]):
            return None
        xs = [low + (high - low) * i / 64 for i in range(65)]
        return sum(at(b, min(x, high)) - at(a, min(x, high)) for x in xs) / len(xs)
    size = mean_gap(a, b)
    gain = mean_gap([(y, x) for x, y in a], [(y, x) for x, y in b])
    return dict(size_pct=None if size is None else 100 * math.expm1(size), equal_size_db=gain)


def summarize(scenes, arm):
    """Per-scene result, geometric mean and worst scene. A missing overlap fails the arm."""
    rows = {}
    for name, arms in scenes.items():
        base, head = arms["offline"], arms[arm]
        rows[name] = {plane: compare(base, head, plane) for plane in "yuv"}
        for clock in ("cpu_s", "wall_s"):
            rows[name][clock + "_speed"] = math.exp(sum(
                math.log(a[clock] / b[clock]) for a, b in zip(base, head)) / len(base))
    sizes = {n: r["y"]["size_pct"] for n, r in rows.items()}
    known = {n: s for n, s in sizes.items() if s is not None}
    geo = lambda values: math.exp(sum(map(math.log, values)) / len(values))
    return dict(
        scenes=rows, missing=sorted(n for n, r in rows.items()
                                   if any(r[p]["size_pct"] is None for p in "yuv")),
        size_pct_geomean=100 * (geo([1 + s / 100 for s in known.values()]) - 1) if known else None,
        size_pct_worst=max(known.items(), key=lambda kv: kv[1]) if known else None,
        cpu_speed_geomean=geo([r["cpu_s_speed"] for r in rows.values()]),
        cpu_speed_worst=min(r["cpu_s_speed"] for r in rows.values()),
        wall_speed_geomean=geo([r["wall_s_speed"] for r in rows.values()]),
    )


def verdict(row):
    """Kill criterion, fixed before measuring. Luma decides; chroma can only veto."""
    if row["missing"]:
        return "hold: no common quality range on " + ", ".join(row["missing"])
    chroma = [r[p]["size_pct"] for r in row["scenes"].values() for p in "uv" if r[p]["size_pct"] is not None]
    worst = row["size_pct_worst"][1]
    if worst > 5 or max(chroma, default=0) > 15:
        return "kill: a scene needs more bytes for the same quality"
    if row["size_pct_geomean"] <= -5 or (row["size_pct_geomean"] <= 1 and row["cpu_speed_geomean"] >= 1.2):
        return "review"
    return "hold: gain too small"


def encode(raw, dst, size, params, rate):
    rate = {"tbr": rate} if params.get("rc") else {"crf": rate}
    settings = {k: v for k, v in {**params, **rate}.items() if k != "preset"}
    if "tbr" in settings:
        settings["tbr"] = f"{settings['tbr']}k"
    args = ["ffmpeg", "-nostdin", "-hide_banner", "-xerror", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", size,
            "-r", "30", *COLOUR, "-i", str(raw), "-c:v", "libsvtav1", "-preset", str(params["preset"]), "-g", "60",
            "-svtav1-params", ":".join(f"{k}={v}" for k, v in settings.items()), *COLOUR, "-f", "ivf", str(dst)]
    with tempfile.TemporaryFile("w+", errors="replace") as log:
        start = time.monotonic()
        child = subprocess.Popen(args, stdout=log, stderr=log)
        _, status, usage = os.wait4(child.pid, 0)
        wall = time.monotonic() - start
        child.returncode = os.waitstatus_to_exitcode(status)
        log.seek(0)
        text = log.read()
    # SVT reports an unknown or rejected option and then encodes without it.
    if child.returncode or re.search(r"Error parsing option|Svt\[error\]", text):
        raise RuntimeError(f"{params}: {text[-1500:]}")
    applied = re.search(r"preset / tune / pred struct\s*:\s*(\d+) / (\S+) / ([^\n]+)", text)
    if not applied or int(applied[1]) != params["preset"]:
        raise RuntimeError(f"preset {params['preset']} was not applied")
    build = re.search(r"SVT \[version\]:\s*([^\n]+)", text)[1].strip()
    return dict(wall_s=wall, cpu_s=usage.ru_utime + usage.ru_stime, build=build)


def picture_psnr(source, decoded, width, height):
    """PSNR per plane, pairing pictures by position.

    ffmpeg's psnr filter pairs by timestamp. With IVF against raw input it
    silently scored each picture against its neighbour.
    """
    import numpy as np
    luma, chroma = width * height, (width // 2) * (height // 2)
    pictures = [np.frombuffer(data, np.uint8).reshape(-1, luma + 2 * chroma) for data in (source, decoded)]
    if pictures[0].shape != pictures[1].shape:
        raise ValueError("wrong decoded picture count")
    sse = np.zeros(3)
    for a, b in zip(*pictures):
        square = (a.astype(np.int32) - b) ** 2
        sse += [part.sum(dtype=np.int64) for part in np.split(square, [luma, luma + chroma])]
    samples = np.array([luma, chroma, chroma]) * len(pictures[0])
    # Cap identical planes so a curve stays finite.
    return {p: 100. if e == 0 else min(100., 10 * math.log10(65025 * n / e)) for p, e, n in zip("yuv", sse, samples)}


def psnr(raw, movie, size):
    decoded = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-i", str(movie), "-fps_mode", "passthrough",
                              "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"], capture_output=True, check=True).stdout
    return picture_psnr(raw.read_bytes(), decoded, *map(int, size.split("x")))


def ivf_payload(path, frames):
    data = path.read_bytes()
    # This benchmark writes one temporal unit per 30 Hz input picture.
    header = struct.pack("<4sHH4s", b"DKIF", 0, 32, b"AV01")
    if len(data) < 32 or not data.startswith(header) or struct.unpack_from("<II", data, 16) != (30, 1):
        raise RuntimeError("expected a 30 Hz AV1 IVF stream")
    offset, total = 32, 0
    for expected in range(frames):
        if offset + 12 > len(data):
            raise RuntimeError("missing or truncated picture")
        size, pts = struct.unpack_from("<IQ", data, offset)
        if pts != expected or not size:
            raise RuntimeError(f"expected nonempty picture {expected}, got timestamp {pts}, size {size}")
        total += size
        offset += 12 + size
    if offset != len(data):
        raise RuntimeError("truncated stream or extra pictures")
    return total


def report(setup, scenes):
    summary = {}
    for arm in setup["arms"]:
        if arm != "offline":
            summary[arm] = summarize(scenes, arm)
            summary[arm]["verdict"] = verdict(summary[arm])
    return dict(**setup, summary=summary, points=scenes)


def merge(shards):
    """Judge scenes measured by separate processes together, under one setup."""
    setups = [{k: v for k, v in s.items() if k not in ("summary", "points")} for s in shards]
    if any(s != setups[0] for s in setups):
        raise ValueError("shards used different builds, arms or settings")
    scenes = {}
    for shard in shards:
        if scenes.keys() & shard["points"].keys():
            raise ValueError("a scene appears in two shards")
        scenes.update(shard["points"])
    return report(setups[0], scenes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arms", nargs="+", choices=ARMS, default=[a for a in ARMS if a != "offline"])
    parser.add_argument("--scenes", nargs="+", choices=SCENES, default=list(SCENES))
    parser.add_argument("--size", default="640x360")
    parser.add_argument("--frames", type=int, default=60)
    parser.add_argument("--crf", type=int, nargs="+", default=[24, 34, 44, 54])
    parser.add_argument("--repeat", type=int, default=1, help="encodes per point; the fastest is kept")
    parser.add_argument("--jobs", type=int, default=1, help="scenes at once; above 1 wall time is not a result")
    parser.add_argument("--work", type=Path, help="directory for scratch movies")
    parser.add_argument("--merge", type=Path, nargs="+", help="combine reports of separate scenes instead of encoding")
    args = parser.parse_args()
    if args.merge:
        print(json.dumps(merge([json.loads(p.read_text()) for p in args.merge]), indent=1))
        return
    if min(args.frames, args.repeat, args.jobs) < 1:
        parser.error("frames, repeat and jobs must be positive")
    if len(set(args.crf)) < 3:
        parser.error("need at least three CRF points")
    arms = ["offline", *(a for a in args.arms if a != "offline")]
    builds = set()

    def scene(name):
        with tempfile.TemporaryDirectory(dir=args.work) as work:
            raw, movie = Path(work) / "in.yuv", Path(work) / "out.ivf"
            subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", SCENES[name].replace("SIZE", args.size),
                            "-frames:v", str(args.frames), "-pix_fmt", "yuv420p", "-f", "rawvideo", str(raw)], check=True)
            result = {arm: [] for arm in arms}
            for i, crf in enumerate(args.crf):
                # Alternate the order so drift on a busy machine does not favour one arm.
                for arm in arms if i % 2 == 0 else [arms[0], *arms[:0:-1]]:
                    rate = crf
                    if ARMS[arm].get("rc"):  # ask for the bitrate the base arm really spent
                        rate = max(1, round(result["offline"][i]["bytes"] * 8 * 30 / args.frames / 1000))
                    runs = []
                    for _ in range(args.repeat):
                        run = encode(raw, movie, args.size, ARMS[arm], rate)
                        builds.add(run.pop("build"))
                        runs.append(dict(rate=rate, bytes=ivf_payload(movie, args.frames),
                                         quality=psnr(raw, movie, args.size), **run))
                    # Keep timing, bytes and quality from the same validated encode.
                    result[arm].append(min(runs, key=lambda run: run["wall_s"]))
                print(f"{name}: {i + 1}/{len(args.crf)} rates", file=sys.stderr, flush=True)
            return result

    with ThreadPoolExecutor(args.jobs) as pool:
        scenes = dict(zip(args.scenes, pool.map(scene, args.scenes)))
    if len(builds) != 1:
        raise RuntimeError(f"encoder changed during the run: {builds}")
    print(json.dumps(report(dict(
        regime="cold software encode, synthetic scenes, PSNR", packet_check="consecutive-30hz",
        build=builds.pop(), size=args.size, frames=args.frames,
        crf=args.crf, jobs=args.jobs, repeat=args.repeat, arms={a: ARMS[a] for a in arms}), scenes), indent=1))


if __name__ == "__main__":
    main()
