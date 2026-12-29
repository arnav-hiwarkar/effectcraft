"""Join one successful PNG export trace to its ordered, independently decoded output."""

import argparse
from collections import Counter
import json
import re
import subprocess
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def decode(pattern, info):
    first, total = info["first_number"], info["total"]
    size = info["width"] * info["height"]
    # Legacy traces were PNG8 only and didn't record the channel layout.
    # For new traces disable FFmpeg's implicit conversion, including rounding
    # 16-bit samples down to eight before comparing frames.
    layouts = {
        (8, "Alpha"): ("+gray", 1), (16, "Alpha"): ("+gray16be", 2),
        (8, "Rgb"): ("+rgb24", 3), (16, "Rgb"): ("+rgb48be", 6),
        (8, "Rgba"): ("+rgba", 4), (16, "Rgba"): ("+rgba64be", 8),
        (None, None): ("rgba", 4),
    }
    key = (info.get("bits"), info.get("channels"))
    require(key in layouts, "invalid PNG output layout")
    pixel_format, stride = layouts[key]
    # Restrict image2's start search to one file. Never silently shift by a
    # missing first picture. No frame-rate conversion or implicit repetition.
    result = subprocess.run([
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-f", "image2",
        "-start_number", str(first), "-start_number_range", "1", "-i", pattern,
        "-frames:v", str(total), "-fps_mode", "passthrough", "-pix_fmt", pixel_format,
        "-f", "framehash", "-hash", "sha256", "-",
    ], check=True, stdout=subprocess.PIPE, text=True)
    hashes = []
    for row in result.stdout.splitlines():
        if row.startswith("#"):
            continue
        stream, _, pts, _, length, digest = map(str.strip, row.split(","))
        require(stream == "0" and int(pts) == len(hashes) and int(length) == size * stride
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
            if name in ("pixels", "reps", "unkeyed"):
                value = json.loads(value.replace("(", "[").replace(")", "]"))
            elif value in ("true", "false"):
                value = value == "true"
            elif re.fullmatch(r"-?\d+", value):
                value = int(value)
            fields[name] = value
        yield kind, fields


def cover(lines):
    """Layer visits include probes and nested draws. Never add these to frame counts."""
    counts = Counter()
    max_footage_hidden = 0
    for line in lines:
        _, marker, message = line.partition(" effectcraft_cover: ")
        if not marker:
            continue
        route = message.split()[0]
        fields = dict(re.findall(r"(\w+)=(-?\w+)", message))
        outcome = fields.get("outcome", fields.get("reason"))
        if route in ("cpu_cover", "GPU"):
            solid = int(fields["solid"])
            if route == "cpu_cover":
                candidates = int(fields["candidates"])
                overwritten = int(fields["overwritten"])
                hidden = solid + overwritten
                counts["cpu_cover.overwritten_layers"] += overwritten
            else:
                # first_seen includes the footage cut in the GPU prefix.
                candidates = int(fields["visible"])
                hidden = int(fields["hidden"])
                counts["GPU.footage_layers"] += hidden - solid
            # A nonempty stack must retain at least the cover itself.
            limit = candidates - 1 if candidates else 0
            require(0 <= solid <= hidden <= limit, "invalid cover counts")
            if route == "cpu_cover":
                max_footage_hidden += limit - hidden
            counts[route + ".candidate_layers"] += candidates
            counts[route + ".hidden_layers"] += hidden
            outcome = "hidden" if hidden else "no_cover"
        elif route == "cpu_footage":
            # Only a successful opacity probe emits this additional cut.
            hidden = int(fields["hidden"])
            require(hidden > 0, "invalid footage cut")
            counts["cpu_footage.hidden_layers"] += hidden
        elif route == "cpu_nested_trim":
            removed = int(fields["before"]) - int(fields["after"])
            counts["nested_trim_px"] += removed
            outcome = "trimmed" if removed else "unchanged"
        elif route == "cpu_matte":
            counts["matte_outside_body_px"] += int(fields["frame"]) - int(fields["pixels"])
        elif route == "cpu_blur" and outcome == "reused":
            counts["blur_reused_px"] += int(fields["pixels"])
        elif route in ("cpu_dependency_walk", "cpu_held_walk"):
            require(outcome in ("complete", "refused") and fields.get("visits", "").isdigit(),
                    "invalid proof walk")
            counts[f"{route}.{outcome}_visits"] += int(fields["visits"])
        elif route == "cpu_content_key":
            require(outcome in ("direct", "nested", "refused", "no_cache"), "invalid content key")
        elif route in ("Cpu", "Gpu") and "writers" in fields:
            route += "_writers"
        counts[route + "." + (outcome or "visits")] += 1
    # Workers and nested draws can interleave. Check the aggregate without
    # assuming a footage event belongs to the last CPU stack in the log.
    require(counts["cpu_footage.hidden_layers"] <= max_footage_hidden, "CPU footage cuts exceed remaining layers")
    return dict(counts) or None


def stage_times(spans, done, encodes):
    """Union per stage, then partition wall by the set of active stages."""
    clock = done.get("clock_ns")
    if clock is None and not spans:
        return None  # Legacy capture.
    wall = done["ns"]
    require(type(clock) is int and 0 <= clock <= wall, "invalid job clock")
    stages = ("render", "render_convert", "convert", "encode", "write")
    edges = []
    for span in spans:
        stage, start, end = span["stage"], span["start"], span["end"]
        require(stage in stages and type(start) is int and type(end) is int
                and 0 <= start <= end <= clock, "invalid stage interval")
        edges.extend(((start, stage, 1), (end, stage, -1)))
    require(sum(s["stage"] == "encode" for s in spans) == encodes, "missing or extra encode span")
    active = Counter()
    union = dict.fromkeys(stages, 0)
    split = dict.fromkeys((*stages, "overlap", "other"), 0)
    previous = 0
    for now, stage, delta in sorted(edges):
        elapsed = now - previous
        if elapsed:
            busy = [key for key in stages if active[key]]
            for key in busy:
                union[key] += elapsed
            bucket = "overlap" if len(busy) > 1 else busy[0] if busy else "other"
            split[bucket] += elapsed
        active[stage] += delta
        previous = now
    split["other"] += wall - previous
    # To reach 1.15x even a free stage must remove 1 - 20/23 of wall.
    # Use inclusive intervals: a busy stage may have no exclusive time.
    below = [key for key, ns in union.items() if 23 * ns < 3 * wall]
    return dict(wall_ns=split, union_ns=union, wall_share={k: v / wall for k, v in split.items()},
                below_1_15x_ceiling=below)


def repeat_proofs(batch, reps, repeats):
    """Partition adjacent repeats by outer run key, preserving ambiguity in older logs."""
    unknown = batch["unknown"]
    require(type(unknown) is int, "invalid unkeyed count")
    if "unkeyed" in batch:
        indices = batch["unkeyed"]
        require(isinstance(indices, list) and len(indices) == unknown
                and all(type(k) is int and k in reps for k in indices)
                and indices == sorted(set(indices)), "invalid unkeyed representatives")
        unkeyed = len(repeats.intersection(indices))
    elif len(repeats) == len(reps):
        unkeyed = unknown
    elif unknown in (0, len(reps)):
        unkeyed = len(repeats) if unknown else 0
    else:
        return 0, 0, len(repeats)
    return len(repeats) - unkeyed, unkeyed, 0


def analyze(trace, hashes):
    require(trace and trace[-1][0] == "done", "unfinished sequence")
    done = trace[-1][1]
    total, wall = done["total"], done["ns"]
    area = done["width"] * done["height"]
    require(total == len(hashes) and total > 0 and area > 0 and wall > 0, "invalid output")
    identical = {i for i in range(1, total) if hashes[i] == hashes[i - 1]}
    if done.get("static_child") == "constant":
        require(len(identical) == total - 1, "static child prediction disagrees with decoded PNGs")
    # An oracle with unlimited history can also catch returns after cuts.
    # This is a separate ceiling, never additive to adjacent repeats.
    seen = set()
    recurring = set()
    for i, digest in enumerate(hashes):
        if digest in seen:
            recurring.add(i)
        seen.add(digest)
    history_ns = encode_upper_ns = 0
    counts = Counter()
    modes = Counter()
    next_frame = charged = traced = 0
    draw = None
    spans = []
    for kind, b in trace[:-1]:
        if kind == "span":
            spans.append(b)
            continue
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
        require(all(b[key] >= 0 for key in ("ns", "disk", "recent", "carry", "held", "rgba", "matte", "unknown")),
                "negative counts or timings")
        for path in ("disk", "recent", "carry", "held", "rgba", "matte"):
            counts[path] += b[path]
        cached = b["disk"] + b["recent"]
        require(cached + b["carry"] + b["held"] + len(reps) == end - first
                and b["rgba"] + b["matte"] <= len(reps) and b["unknown"] <= len(reps),
                "inconsistent reuse counts")
        require((not b["rgba"] or b["slot"] == "rgba") and (not b["matte"] or b["slot"] == "matte"),
                "encode hit without matching reuse slot")
        # Only representatives missing both encoded-file caches reach PNG.
        # Batches are serial, but render, compression and writes inside one
        # can overlap. Include its wall once in the upper bound only.
        encodes = len(reps) - b["rgba"] - b["matte"]
        counts["png_encodes"] += encodes
        if encodes:
            encode_upper_ns += b["ns"]
        for key in ("renderer", "slot", "parts"):
            modes[f"{key}={b[key]}"] += end - first - cached
        counts["representatives"] += len(reps)
        reason = "unproven_picture" if b["proof"] == "eligible" else b["proof"]
        modes["no_key=" + reason] += b["unknown"]
        if b["slot"] in ("rgba", "matte"):
            slot = b["slot"]
            counts[slot + "_miss"] += len(reps) - b[slot]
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
        repeats = identical & reps
        keyed, unkeyed, unclassified = repeat_proofs(b, reps, repeats)
        counts["repeat_representatives"] += len(repeats)
        counts["repeat_keyed_representatives"] += keyed
        counts["repeat_unkeyed_representatives"] += unkeyed
        counts["repeat_unclassified_representatives"] += unclassified
        modes["repeat_no_key=" + reason] += unkeyed
        counts["repeat_draw_requests"] += len(identical.intersection(pixels))
        traced += b["ns"]
        if not recurring.isdisjoint(reps) or not recurring.isdisjoint(pixels):
            history_ns += b["ns"]
        # Charge the entire mixed batch, even if only one frame could benefit.
        # A carry may still be drawn inside shared(), despite no compression.
        if not identical.isdisjoint(reps) or not identical.isdisjoint(pixels):
            charged += b["ns"]
    require(next_frame == total and draw is None and traced <= wall, "incomplete or impossible timing")
    counts["avoided_request_px"] = total * area - counts["requested_px"]
    verdict = ("kill_principal" if 4 * charged < wall else
               "insufficient_alone" if 169 * charged < 69 * wall else "needs_ablation")
    stages = stage_times(spans, done, counts["png_encodes"])
    if stages is not None:
        encode_upper_ns = stages["union_ns"]["encode"]
        require(encode_upper_ns <= traced, "encode exceeds batch time")
    png_encode = dict(lower_ns=0, upper_ns=encode_upper_ns, upper_share=encode_upper_ns / wall,
                      screen="below_15_percent" if 20 * encode_upper_ns < 3 * wall else "unresolved")
    return dict(export=done, stages=stages, png_encode=png_encode, recurring=len(recurring), unlimited_history_batch_share=history_ns / wall,
                adjacent_equal=len(identical), counts=dict(counts), modes=dict(modes),
                candidate_batch_ns=charged, candidate_batch_share=charged / wall, verdict=verdict)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scene")
    parser.add_argument("regime", choices=["cold", "iterative"])
    parser.add_argument("trace", type=Path)
    parser.add_argument("pattern", help="ffmpeg image2 pattern, e.g. title-%05d.png")
    args = parser.parse_args()
    lines = args.trace.read_text().splitlines()
    records = list(events(lines))
    require(records and records[-1][0] == "done", "missing completion record")
    info = records[-1][1]
    frames = decode(args.pattern, info)
    print(json.dumps(dict(scene=args.scene, regime=args.regime, format=f"PNG{info.get('bits', 8)}", layers=cover(lines),
                          **analyze(records, frames)), indent=2))
