"""Single-scene, single-mode PSNR diagnostic for paired native 4:2:0 exports."""

import argparse
import json
import math
import re
import statistics
from pathlib import Path

from corpus_gate import SIDES, digest, file_hash, unique
from movie_gate import inspect_movie, probe, rational, require, run


PLANES = ("y", "u", "v")
REFERENCE_RANGES = {"tv": "limited", "pc": "full"}
REFERENCE_QUEUE_BYTES = 256 << 20


def interpolate(curve, x):
    for (a, left), (b, right) in zip(curve, curve[1:]):
        if a <= x <= b:
            return left + (right - left) * ((x - a) / (b - a))
    raise ValueError("cannot extrapolate")


def joint_knots(base, head):
    lo = max(base[0][0], head[0][0])
    hi = min(base[-1][0], head[-1][0])
    require(hi > lo, "empty overlap")
    return sorted({lo, hi} | {x for x, _ in base + head if lo < x < hi})


def curve(points, plane, count):
    require(len(points) >= 4, "need four support points per side and mode")
    rates, quality = [], []
    for point in points:
        size = point["video_bytes"]
        require(type(size) is int and size > 0, "invalid video payload length")
        q = point[plane]
        require(len(q) == count and count > 0 and all(math.isfinite(x) for x in q),
                "incomplete or nonfinite per-frame quality")
        # Average normalized squared errors in the linear domain, then convert to dB.
        pooled = -10 * math.log10(statistics.fmean(10 ** (-x / 10) for x in q))
        log_rate = math.log(size)
        require(not rates or log_rate > rates[-1][0], "video bytes must strictly increase")
        require(not quality or pooled > quality[-1][0], "flat or non-monotonic quality")
        quality.append((pooled, log_rate))
        rates.append((log_rate, q))
    return quality, rates


def compare(base, head, plane, count):
    bq, br = curve(base, plane, count)
    hq, hr = curve(head, plane, count)
    knots = joint_knots(bq, hq)
    delta = [(x, interpolate(hq, x) - interpolate(bq, x)) for x in knots]
    width = knots[-1] - knots[0]
    integral = math.fsum((b - a) * (l + r) / 2
                         for (a, l), (b, r) in zip(delta, delta[1:]))

    # A difference of two piecewise linear curves is linear between consecutive
    # knots of their union. Checking all those knots finds every interpolated minimum.
    sizes = joint_knots(br, hr)
    worst = None
    for i in range(count):
        b = [(x, q[i]) for x, q in br]
        h = [(x, q[i]) for x, q in hr]
        low = min((interpolate(h, x) - interpolate(b, x), i, x) for x in sizes)
        if worst is None or low < worst:
            worst = low
    return {
        "bd_rate_pct": 100 * math.expm1(integral / width),
        "overlap_db": [knots[0], knots[-1]], "overlap_width_db": width,
        "matched_video_bytes": [math.exp(x) for x in sizes],
        "worst_frame": worst[1], "worst_frame_delta_db": worst[0],
        "worst_at_video_bytes": math.exp(worst[2]),
    }


def reference_input(source, plan):
    """Rawvideo has no tags. Only the producer can declare its signal range."""
    signal = plan.get("reference_color_range")
    require(signal in ("tv", "pc"), "missing or unsupported reference color range")
    require(signal == plan["color_range"], "reference and movie color ranges differ")
    w, h, fmt = plan["width"], plan["height"], plan["pix_fmt"]
    require(all(type(x) is int and x > 0 for x in (w, h, plan["frames"])), "source shape")
    require(fmt in ("yuv420p", "yuv420p10le"), "unsupported source pixel format")
    samples = w * h + 2 * ((w + 1) // 2) * ((h + 1) // 2)
    stride = samples * (2 if fmt == "yuv420p10le" else 1)
    require(source.stat().st_size == stride * plan["frames"], "source byte count")
    # The raw demuxer emits one packet per frame. Bound both bytes and slots,
    # even for a long study or a tiny fixture. A single frame must fit.
    slots = min(plan["frames"] + 1, 128, REFERENCE_QUEUE_BYTES // stride)
    require(slots > 0, "reference frame exceeds input queue budget")
    return str(slots), REFERENCE_RANGES[signal]


def point(movie, source, plan):
    """Calculate PSNR from independent decode against raw pre-encode planes."""
    queue, signal = reference_input(source, plan)
    inspect_movie(movie, plan)
    packets = probe(movie, "-select_streams", "v:0", "-show_packets",
                    "-show_entries", "packet=size")["packets"]
    sizes = [int(packet["size"]) for packet in packets]
    require(sizes and min(sizes) > 0, "missing compressed video payload")
    fps = rational(plan["fps"])
    # PTS were independently checked above. Use the source time base for both
    # filter inputs so neither frame interpolation nor repeated frames are needed.
    align = f"settb=expr={fps.denominator}/{fps.numerator},setpts=N"
    with source.open("rb") as raw:
        stats = run(
            "ffmpeg", "-nostdin", "-xerror", "-err_detect", "explode", "-i", movie,
            "-thread_queue_size", queue, "-f", "rawvideo", "-pixel_format", plan["pix_fmt"], "-video_size",
            f'{plan["width"]}x{plan["height"]}', "-framerate", plan["fps"], "-i", "pipe:0",
            "-lavfi", f"[0:v]{align}[a];[1:v]{align},setparams=range={signal}[b];"
            "[a][b]psnr=stats_file=-:shortest=1:repeatlast=0",
            "-an", "-fps_mode", "passthrough", "-f", "null", "-", stdin=raw,
        )
    result = {"video_bytes": sum(sizes), **{p: [] for p in PLANES}}
    rows = stats.splitlines()
    require(len(rows) == plan["frames"], "missing PSNR frames")
    for n, row in enumerate(rows, 1):
        fields = dict(t.split(":", 1) for t in row.split())
        require(int(fields["n"]) == n, "PSNR frame order")
        for p in PLANES:
            q = float(fields["psnr_" + p])
            require(math.isfinite(q), "undefined PSNR, use exact checks on lossless planes")
            result[p].append(q)
    return result


def diagnose(plan, folder):
    require(plan["mode"] in ("cq", "bitrate"), "one rate mode per study")
    require(plan["scene"] and re.fullmatch("[1-9][0-9]*[.][1-9][0-9]*", plan["run"]),
            "missing scene or CI run.attempt")
    require(plan["base"]["commit"] != plan["head"]["commit"], "same build commit")
    source = (folder / plan["reference"]).resolve(strict=True)
    require(file_hash(source) == plan["reference_sha256"], "source reference mismatch")
    evidence = {}
    for side in SIDES:
        build = plan[side]
        require(re.fullmatch("[0-9a-f]{40}", build["commit"]), "missing build commit")
        movies = build["movies"]
        settings = [m["setting"] for m in movies]
        require(len(movies) >= 4 and len(set(settings)) == len(movies) and all(
            type(x) in (int, float) and math.isfinite(x) for x in settings),
            "insufficient distinct finite settings")
        evidence[side] = []
        for item in movies:
            path = (folder / item["path"]).resolve(strict=True)
            require(file_hash(path) == item["sha256"], "movie digest mismatch")
            sample = point(path, source, plan)
            sample.update(setting=item["setting"], sha256=item["sha256"])
            evidence[side].append(sample)
    require(file_hash(source) == plan["reference_sha256"], "source changed")
    return {
        "status": "HOLD: PSNR diagnostic only. Missing MS-SSIM, VMAF where applicable, "
                  "reconstruction and corpus acceptance evidence.",
        "method": "piecewise linear in natural log of video payload bytes and PSNR dB, "
                  "common interval only, zero-based frame numbers",
        "manifest": digest(plan), "scene": plan["scene"], "mode": plan["mode"],
        "metrics": {p: compare(evidence["base"], evidence["head"], p, plan["frames"])
                    for p in PLANES},
        "measurements": evidence,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("manifest", type=Path)
    manifest = parser.parse_args().manifest
    data = json.loads(manifest.read_text(), object_pairs_hook=unique)
    print(json.dumps(diagnose(data, manifest.parent), allow_nan=False))
