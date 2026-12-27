"""Join one successful PNG8 export trace to its ordered, independently decoded output."""

import argparse
from collections import Counter
import json
import re
import subprocess
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def decode(pattern, first, total, size):
    # Restrict image2's start search to one file. Never silently shift by a
    # missing first picture. No frame-rate conversion or implicit repetition.
    result = subprocess.run([
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-f", "image2",
        "-start_number", str(first), "-start_number_range", "1", "-i", pattern,
        "-frames:v", str(total), "-vsync", "0", "-pix_fmt", "rgba",
        "-f", "framehash", "-hash", "sha256", "-",
    ], check=True, capture_output=True, text=True)
    hashes = []
    for row in result.stdout.splitlines():
        if row.startswith("#"):
            continue
        stream, _, pts, _, length, digest = map(str.strip, row.split(","))
        require(stream == "0" and int(pts) == len(hashes) and int(length) == size * 4
                and re.fullmatch("[a-f0-9]{64}", digest), "invalid decoded frame")
        hashes.append(digest)
    require(len(hashes) == total, "missing output frames")
    return hashes


def events(lines):
    for line in lines:
        if not line.startswith("png_census "):
            continue
        _, kind, data = line.strip().split(" ", 2)
        fields = {}
        for field in re.split(r" (?=[a-z_]+=)", data):
            name, value = field.split("=", 1)
            require(name not in fields, "duplicate field")
            if name in ("pixels", "reps"):
                value = json.loads(value.replace("(", "[").replace(")", "]"))
            elif value.isdecimal():
                value = int(value)
            fields[name] = value
        yield kind, fields


def analyze(trace, hashes):
    require(trace and trace[-1][0] == "done", "unfinished sequence")
    done = trace[-1][1]
    total, wall = done["total"], done["ns"]
    area = done["width"] * done["height"]
    require(total == len(hashes) and total > 0 and area > 0 and wall > 0, "invalid output")
    identical = {i for i in range(1, total) if hashes[i] == hashes[i - 1]}
    counts = Counter()
    modes = Counter()
    next_frame = charged = traced = 0
    draw = None
    for kind, b in trace[:-1]:
        if kind == "draw":
            require(draw is None, "extra damage record")
            draw = b
            continue
        first, end = b["first"], b["end"]
        require(first == next_frame < end <= total, "gap or overlapping batches")
        next_frame = end
        if kind == "cycle":
            require(end == total and draw is None and first > 0, "invalid replay")
            counts["cycle"] += end - first
            continue
        require(kind == "batch" and not b["skipped"], "need a fresh output directory")
        reps = set(b["reps"])
        require(b["reps"] == sorted(reps) and all(first <= k < end for k in reps),
                "invalid representatives")
        for path in ("disk", "recent", "carry", "held", "rgba", "matte"):
            counts[path] += b[path]
        cached = b["disk"] + b["recent"]
        require(cached + b["carry"] + b["held"] + len(reps) == end - first
                and b["rgba"] + b["matte"] <= len(reps) and b["unknown"] <= len(reps),
                "inconsistent reuse counts")
        for key in ("renderer", "slot", "parts"):
            modes[f"{key}={b[key]}"] += end - first - cached
        counts["representatives"] += len(reps)
        modes["no_key=" + b["proof"]] += b["unknown"]
        counts["keyed_representatives"] += len(reps) - b["unknown"]
        require((draw is not None) == (b["parts"] == "enabled"), "missing or extra damage record")
        if draw is not None:
            pixels = dict(draw["pixels"])
            require(draw["frames"] == end - first - cached and len(pixels) == len(draw["pixels"])
                    and all(first <= k < end and 0 < n <= area for k, n in pixels.items()),
                    "invalid damage footprint")
            modes["damage=" + draw["mode"]] += draw["frames"]
            counts["partial"] += sum(n < area for n in pixels.values())
            counts["no_draw_shared"] += draw["frames"] - len(pixels)
            draw = None
        else:
            # Full-frame requests, including any later preview/GPU cache hits.
            pixels = dict.fromkeys(reps, area)
        counts["requested_px"] += sum(pixels.values())
        counts["repeat_requested_px"] += sum(pixels[k] for k in identical.intersection(pixels))
        counts["repeat_representatives"] += len(identical & reps)
        counts["repeat_draw_requests"] += len(identical.intersection(pixels))
        traced += b["ns"]
        # Charge the entire mixed batch, even if only one frame could benefit.
        # A carry may still be drawn inside shared(), despite no compression.
        if not identical.isdisjoint(reps) or not identical.isdisjoint(pixels):
            charged += b["ns"]
    require(next_frame == total and draw is None and traced <= wall, "incomplete or impossible timing")
    counts["avoided_request_px"] = total * area - counts["requested_px"]
    verdict = ("kill_principal" if 4 * charged < wall else
               "insufficient_alone" if 169 * charged < 69 * wall else "needs_ablation")
    return dict(export=done, adjacent_equal=len(identical), counts=dict(counts), modes=dict(modes),
                candidate_batch_ns=charged, candidate_batch_share=charged / wall, verdict=verdict)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scene")
    parser.add_argument("regime", choices=["cold", "iterative"])
    parser.add_argument("trace", type=Path)
    parser.add_argument("pattern", help="ffmpeg image2 pattern, e.g. title-%05d.png")
    parser.add_argument("--first", type=int, required=True)
    args = parser.parse_args()
    records = list(events(args.trace.read_text().splitlines()))
    require(records and records[-1][0] == "done", "missing completion record")
    info = records[-1][1]
    frames = decode(args.pattern, args.first, info["total"], info["width"] * info["height"])
    print(json.dumps(dict(scene=args.scene, regime=args.regime, format="PNG8",
                          **analyze(records, frames)), indent=2))
