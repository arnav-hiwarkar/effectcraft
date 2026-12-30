"""Check the renderer's pre-draw damage footprints against baseline raw RGB."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import numpy as np

from run import decode, digest


def parse_trace(lines, w, h, n, *, bands=False, cuts=(), reveal_tick=None):
    """One fresh export process. Workers can report frames in any order."""
    jobs, rows, culls = set(), {}, Counter()
    draws = {}
    batches = []
    for line in lines:
        if not line.startswith(("split_census ", "cpu_regions ", "cpu_band_batch ", "cpu_cover ", "cpu_footage ",
                                "cpu_footage_decline ", "cpu_skip ", "cpu_hold ", "cpu_grade ", "cpu_nested_warm ", "cpu_nested_trim ")):
            continue
        kind, fields = line.split(" ", 1)
        fields, _, regions = fields.partition(" rects=")
        if kind == "cpu_band_batch":
            job, _, frames = fields.partition(" frames=")
            if not job.startswith("job="):
                raise ValueError("missing job identity")
            jobs.add(job[4:])
            batch = json.loads(frames)
            if not isinstance(batch, list) or not all(type(k) is int for k in batch):
                raise ValueError("invalid batch")
            batches.extend(batch)
            continue
        data = dict(field.split("=", 1) for field in fields.split())
        if kind == "cpu_regions":
            jobs.add(data["job"])
            k, count, pixels = (int(data[key]) for key in ("frame", "count", "pixels"))
            if k in draws or not 0 < k < n or not 2 <= count <= 4:
                raise ValueError("ambiguous split draw")
            draws[k] = (count, pixels)
        elif kind == "cpu_nested_warm":
            if reveal_tick is not None and int(data["tick"]) < reveal_tick:
                raise ValueError("precomp warmed behind the panel")
            culls["nested_warm_calls"] += 1
        elif kind == "cpu_nested_trim":
            before, after = int(data["before"]), int(data["after"])
            if not 0 <= after <= before:
                raise ValueError("invalid precomp trim")
            culls["nested_trim_calls"] += 1
            if after < before:
                culls["nested_reductions"] += 1
                culls["nested_trim_pixels"] += before - after
        elif kind == "cpu_cover":
            culls["passes"] += 1
            for key in ("candidates", "overwritten", "solid"):
                culls[key] += int(data[key])
        elif kind == "cpu_hold":
            culls["cover_keys"] += 1
        elif kind == "cpu_grade":
            # Worker traces interleave. A retry length is a remaining suffix,
            # possibly including later bailouts, never a count of table hits.
            if data.keys() == {"fallback", "retry"}:
                skip, suffix = int(data["fallback"]), int(data["retry"])
                if skip <= 0 or suffix < 0 or (suffix and (skip % 512 or suffix < 512)):
                    raise ValueError("invalid pointwise bailout")
                culls["grade_bailouts"] += 1
                culls["grade_restarts"] += int(suffix > 0)
                culls["grade_fallback_pixels"] += skip
                continue
            if data.keys() == {"sparse_repair"}:
                repaired = int(data["sparse_repair"])
                if not 1 <= repaired <= 256:
                    raise ValueError("invalid pointwise repair")
                culls["grade_repair_pixels"] += repaired
                continue
            scope = "window" if data["window"] == "true" else "canvas"
            culls[scope + "_lookups"] += 1
            culls[scope + "_grade_pixels"] += int(data["pixels"])
            if int(data["layers"]) > 1:
                culls[scope + "_fused_runs"] += 1
        elif kind == "cpu_footage":
            culls["footage_covers"] += 1
            culls["footage"] += int(data["hidden"])
        elif kind == "cpu_footage_decline":
            culls["footage_decline_" + data["outcome"]] += 1
        elif kind == "cpu_skip":
            if reveal_tick is not None and data["reason"] == "nested_covered" and int(data["tick"]) >= reveal_tick:
                raise ValueError("precomp still hidden after panel exit")
            culls[data["reason"]] += 1
        else:
            jobs.add(data["job"])
            k = int(data["frame"])
            if k in rows or not 0 < k < n or data["size"] != f"{w}x{h}" or len(jobs) != 1:
                raise ValueError("ambiguous damage trace")
            box, planned = int(data["box_px"]), int(data["planned_px"])
            if not 0 <= planned <= box <= w*h:
                raise ValueError("invalid draw area")
            if regions == "None":
                rects = None
            else:
                match = re.fullmatch(r"Some\((\[.*\])\)", regions)
                if not match:
                    raise ValueError("incomplete region record")
                rects = json.loads(match[1])
                if not isinstance(rects, list) or len(rects) > 128:
                    raise ValueError("invalid footprint list")
            rows[k] = (box, planned, rects)
    if bands:
        if len(jobs) != 1 or sorted(batches) != list(range(n)):
            raise ValueError("incomplete band instrumentation or bypassed shared renderer")
        expected = {k for k, (box, planned, _) in rows.items() if planned < box}
        if draws.keys() != expected:
            raise ValueError("split plans and completed draws differ")
        culls.update(transitions=n - 1 - len(cuts), split_draws=0, split_pixels=0, saved_box_pixels=0)
        for k, (count, pixels) in draws.items():
            box, planned, rects = rows[k]
            if not rects or pixels != planned or pixels <= 0:
                raise ValueError("split draw does not match damage proof")
            if k in cuts:
                continue
            culls["split_draws"] += 1
            culls[f"regions_{count}"] += 1
            culls["split_pixels"] += pixels
            culls["saved_box_pixels"] += box - pixels
    elif draws or batches:
        raise ValueError("unexpected split draw in observation mode")
    if not rows and not culls:
        raise ValueError("no census events from this binary")
    return rows, culls


def inspect(frames, rows, cuts):
    """Each cut starts a new shot. Missing proofs cost the entire canvas."""
    shots = []
    previous = None
    for k, current in enumerate(frames):
        h, w, _ = current.shape
        if k == 0 or k in cuts:
            totals = Counter(start=k, frames=1, box_px=w*h, planned_px=w*h, union_px=w*h)
            shots.append(totals)
        else:
            totals["frames"] += 1
            changed = np.any(previous != current, axis=2)
            totals["changed_px"] += int(changed.sum())
            box, planned, rects = rows.get(k, (w*h, w*h, None))
            totals["box_px"] += box
            totals["planned_px"] += planned
            if rects is None:
                totals["unknown" if k in rows else "missing"] += 1
                totals["union_px"] += w*h
            else:
                mask = np.zeros((h, w), dtype=bool)
                for x, y, right, bottom in rects:
                    if not (0 <= x < right <= w and 0 <= y < bottom <= h) or (x | y | right | bottom) & 1:
                        raise ValueError("invalid chroma footprint")
                    mask[y:bottom, x:right] = True
                outside = int(np.count_nonzero(changed & ~mask))
                if outside:
                    raise ValueError(f"frame {k} has {outside} changed pixels outside damage")
                union = int(mask.sum())
                if union > planned:
                    raise ValueError("draw plan smaller than the footprint union")
                totals["union_px"] += union
                totals["complete"] += 1
        previous = current
    return shots


def decoded(movie, hashes, w, h):
    command = ["ffmpeg", "-v", "error", "-xerror", "-threads", "1", "-i", movie, "-map", "0:v:0",
               "-fps_mode", "passthrough", "-threads", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]
    with subprocess.Popen(command, stdout=subprocess.PIPE) as process:
        try:
            for k, expected in enumerate(hashes):
                data = process.stdout.read(w*h*3)
                if len(data) != w*h*3 or hashlib.sha256(data).hexdigest() != expected:
                    raise ValueError(f"baseline mismatch at frame {k}")
                yield np.frombuffer(data, np.uint8).reshape(h, w, 3)
            if process.stdout.read(1) or process.wait(timeout=30):
                raise ValueError("unexpected extra frames or decode failure")
        finally:
            if process.poll() is None:
                process.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("scene")
    parser.add_argument("width", type=int)
    parser.add_argument("height", type=int)
    parser.add_argument("frames", type=int)
    parser.add_argument("--cuts", type=int, nargs="*", default=[])
    parser.add_argument("--work", type=Path)
    parser.add_argument("--bands", action="store_true")
    parser.add_argument("--covered-holds", action="store_true")
    parser.add_argument("--window-grades", action="store_true")
    parser.add_argument("--pointwise-retry", action="store_true",
                        help="enable CPU table retries on the candidate and require a restart")
    args = parser.parse_args()
    w, h, n = args.width, args.height, args.frames
    if min(w, h) <= 0 or (w | h) & 1 or n < 2 or args.scene == "alpha":
        parser.error("expected even RGB geometry and at least two frames")
    if args.cuts != sorted(set(args.cuts)) or any(not 0 < k < n for k in args.cuts):
        parser.error("cuts must be strictly increasing interior frame indices")
    env = {k: v for k, v in os.environ.items() if not k.startswith("EFFECTCRAFT_")}
    with tempfile.TemporaryDirectory(dir=args.work) as tmp:
        base, head = (Path(tmp) / name for name in ("base.mov", "head.mov"))
        def export(exe, path, settings):
            return subprocess.run([exe.resolve(strict=True), args.scene, "raw", str(w), str(h), str(n), path],
                                  check=True, text=True, capture_output=True, timeout=300, env=settings).stderr
        identities = [digest(exe) for exe in (args.base, args.candidate)]
        export(args.base, base, env)
        info, hashes = decode(base, (w, h), "raw", False)
        if info["pix_fmt"] != "rgb24" or len(hashes) != n:
            raise ValueError("expected complete RGB24 baseline")
        settings = dict(env, EFFECTCRAFT_SPLIT_CENSUS="1", EFFECTCRAFT_TESSERA_SPLIT_DAMAGE="0",
                        EFFECTCRAFT_TESSERA_DAMAGE_BANDS=str(int(args.bands)),
                        EFFECTCRAFT_TESSERA_COVERED_HOLDS=str(int(args.covered_holds)),
                        EFFECTCRAFT_TESSERA_WINDOW_GRADES=str(int(args.window_grades)))
        if args.pointwise_retry:
            settings["EFFECTCRAFT_POINTWISE_RETRY"] = "1"
        trace = export(args.candidate, head, settings)
        probe = subprocess.check_output([
            "ffprobe", "-v", "error", "-select_streams", "v:0", "-of", "json",
            "-show_entries", "stream=width,height,pix_fmt,codec_name", head,
        ], timeout=90)
        if json.loads(probe)["streams"] != [info]:
            raise ValueError("candidate video format differs from baseline")
        # The panel ends at composition frame 15 (30 fps), independent of
        # export start. The marker changes every frame, even under cover.
        reveal = 254_016_000_000 // 2 if args.scene == "pre-reveal" else None
        rows, culls = parse_trace(trace.splitlines(), w, h, n, bands=args.bands, cuts=args.cuts, reveal_tick=reveal)
        if args.pointwise_retry and not culls["grade_restarts"]:
            raise ValueError("no pointwise table restart observed")
        shots = inspect(decoded(head, hashes, w, h), rows, args.cuts)
        if identities != [digest(exe) for exe in (args.base, args.candidate)]:
            raise ValueError("binary changed during census")
        if args.scene in ("pre-covered", "pre-panels") and (not culls["nested_covered"] or culls["nested_warm_calls"]):
            raise ValueError("hidden precomp was warmed or the proof never ran")
        if args.scene in ("pre-translucent", "pre-seam") and (culls["nested_covered"] or not culls["nested_warm_calls"]):
            raise ValueError("a visible precomp must retain nested demand")
        if args.scene == "pre-reveal" and n >= 6 and (not culls["nested_covered"] or not culls["nested_warm_calls"]):
            raise ValueError("missing covered samples or reveal")
        if args.scene in ("pre-blur", "pre-echo") and w >= 640 and h >= 360 and not culls["nested_reductions"]:
            raise ValueError("precomp trim failed to reduce any buffer")
        if args.bands and args.scene == "moving" and (w, h) == (1920, 1080) and not args.cuts and not culls["regions_4"]:
            raise ValueError("four-row positive control did not draw four regions")
        if args.covered_holds and args.scene in ("hidden", "graded-cover") and not culls["cover_keys"]:
            raise ValueError("opaque cover proof did not run")
        if args.window_grades and args.scene == "graded-patch" and not culls["window_fused_runs"]:
            raise ValueError("window grade fusion did not run")
        print(json.dumps(dict(scene=args.scene, size=[w, h], frames=n, binary_sha256=identities,
                              bands=args.bands, covered_holds=args.covered_holds, window_grades=args.window_grades, unique_rgb=len(set(hashes)),
                              pointwise_retry=args.pointwise_retry, shots=shots, cpu_events=culls, matched_frames=len(hashes))))


if __name__ == "__main__":
    main()
