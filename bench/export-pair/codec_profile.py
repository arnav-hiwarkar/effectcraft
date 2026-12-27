"""Attribute a cold software export using its driver report and gprofng function table."""
import argparse
from collections import Counter
import json
import math
from pathlib import Path
import re


def profile(report, functions):
    _, _, _, _, wall, render, encoder = report.split()
    wall, render = float(wall), float(render)
    encode = float(encoder.removeprefix("Some(").removesuffix(")"))
    if not all(math.isfinite(v) and 0 < v <= wall for v in (wall, render, encode)):
        raise ValueError("need positive single-stream stage clocks bounded by export wall")
    # gprofng display text -functions. Inclusive samples count ancestors again.
    cpu = Counter()
    total = None
    for line in functions:
        match = re.fullmatch(r"\s*([\d.]+)\s+[\d.]+\s+[\d.]+\s+[\d.]+\s+(.+)", line.rstrip())
        if not match:
            continue
        seconds, symbol = match.groups()
        if symbol == "<Total>":
            if total is not None:
                raise ValueError("multiple profiles")
            total = float(seconds)
            continue
        if "craft_video::hevc::encode" in symbol or "craft_video::av1::encode" in symbol:
            stage = "encode"
        elif "effectcraft_raster::yuv::" in symbol:
            stage = "convert"
        elif "effectcraft_render::" in symbol or "effectcraft_raster::" in symbol:
            stage = "render"
        else:
            stage = "other"
        cpu[stage] += float(seconds)
    if not total or not cpu["encode"] or not math.isclose(sum(cpu.values()), total, abs_tol=.001):
        raise ValueError("missing codec symbols or incomplete exclusive CPU table")
    # For single-stream jobs, overlap is bounded by inclusion-exclusion.
    # The driver charges packing to rendering. Only samples distinguish them.
    return dict(wall_s=wall, encode_busy_s=encode, render_with_conversion_busy_s=render,
                overlap_bounds_s=[max(0, render + encode - wall), min(render, encode)],
                exclusive_cpu_s=dict(cpu), sampled_cpu_s=total)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("functions", type=Path)
    args = parser.parse_args()
    print(json.dumps(profile(args.report.read_text().strip().splitlines()[-1],
                             args.functions.read_text().splitlines()), indent=2))
