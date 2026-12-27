"""Measure one or compare two seek_census builds, one process per export."""
import argparse
import csv
from fractions import Fraction
import json
import math
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time

from run import decode, digest, job_env

# Demand counts distinct active source positions, including both halves of the split.
CASES = {"linear": ["0:120"], "trimmed-short": ["180:30"], "trimmed": ["180:120"],
         "edits": ["0:37", "180:29", "50:54"],
         "simultaneous-short": ["0+180:30"], "simultaneous": ["0+180:120"]}
GOP_CASES = {
    f"{label}-{kind}": [f"{position}:24"]
    for label, start in (("sync", 0), ("deep", 570))
    for kind, position in (("left", start), ("right", start + 600), ("split", f"{start}+{start + 600}"))
}
SCENES = {"demo": (1920, 1080), "title": (640, 360), "moving": (640, 360),
          "heavy": (640, 360), "alpha": (640, 360), "odd": (641, 359)}
SCENE_CASES = {name + suffix: [f"180:{length}"] for name in SCENES
               for suffix, length in (("-control", 48), ("-short", 12), ("", 48))}
NEAR_UNIT = (0.9, 1.1)
EXCESS = 1.5
RESTART_RATE = 0.1


def relative_work(split, left, right):
    """Compare pictures and packet feeds to two cold, independent decodes."""
    if split["requested_positions"] != left["requested_positions"] + right["requested_positions"]:
        raise ValueError("different source demand")
    result = {}
    for key in ("pictures", "packets"):
        separate = left[key] + right[key]
        if min(left[key], right[key], split[key]) <= 0:
            raise ValueError("missing decoder count")
        result[key + "_vs_separate"] = split[key] / separate
    return result


def counters(output, spans, artwork=None, control=False):
    row, = csv.DictReader(output.splitlines())
    if artwork and (row.get("scene"), row.get("mode")) != (artwork, "generated" if control else "overlay"):
        raise ValueError("missing or mismatched scene receipt")
    counts = {k: int(row[k]) for k in ("output", "pictures", "packets", "seeks", "hits", "misses", "evictions")}
    frames = sum(int(s.split(":")[1]) for s in spans)
    demand = sum(int(s.split(":")[1]) * len(set(map(int, s.split(":")[0].split("+")))) for s in spans)
    if control:
        demand = 0
        if any(counts[k] for k in ("pictures", "packets", "seeks")):
            raise ValueError("unexpected decoder work in generated control")
    elif not counts["pictures"] or (artwork and not counts["packets"]):
        raise ValueError("missing decoder work")
    if counts["output"] != frames or frames <= 0 or min(counts.values()) < 0:
        raise ValueError("incomplete export or invalid decoder counters")
    wall = float(row["wall_seconds"])
    if not math.isfinite(wall) or wall <= 0:
        raise ValueError("invalid export wall time")
    # Older archived binaries do not have a decoder clock.
    if "decode_ns" in row:
        counts["decode_ns"] = int(row["decode_ns"])
        if counts["decode_ns"] < 0:
            raise ValueError("decoder clock reset")
    return dict(**counts, requested_positions=demand, pictures_per_output=counts["pictures"] / frames,
                pictures_per_position=counts["pictures"] / demand if demand else None,
                packets_per_output=counts["packets"] / frames,
                packets_per_position=counts["packets"] / demand if demand else None, wall_seconds=wall)


def marginal(short, long):
    """Estimate incremental decoder work after paying the same initial seek."""
    extra = long["requested_positions"] - short["requested_positions"]
    if extra <= 0:
        raise ValueError("expected additional requested pictures")
    # Separate exports may select different plans or have different lookahead.
    # A negative difference is inconclusive, never a zero-cost suffix.
    return {key + "_per_added_position": (long[key] - short[key]) / extra if long[key] >= short[key] else None
            for key in ("pictures", "packets", "seeks") if key in short and key in long}


def regime(row):
    pictures, packets, seeks = (row.get(k + "_per_added_position") for k in ("pictures", "packets", "seeks"))
    if None in (pictures, packets, seeks):
        return "inconclusive"
    if NEAR_UNIT[0] <= pictures <= NEAR_UNIT[1]:
        if NEAR_UNIT[0] <= packets <= NEAR_UNIT[1] and seeks < RESTART_RATE:
            return "near_unit"
        return "near_unit_pictures_only"
    if pictures >= EXCESS and packets >= EXCESS:
        return "seek_storm_candidate" if seeks >= RESTART_RATE else "excess_without_frequent_seeks"
    return "inconclusive"


def decision(rows):
    """Require agreement across trials. The caller has verified output parity."""
    states = {}
    for arm in rows[0]:
        observations = {regime(pair[arm]) for pair in rows}
        states[arm] = observations.pop() if len(rows) >= 2 and len(observations) == 1 else "inconclusive"
    head = states["head"]
    verdict = head
    if head.startswith("near_unit"):
        verdict = "kill_repeated_picture_work"
        if states.get("base") == "seek_storm_candidate" and head == "near_unit" and all(
                pair["head"][key] < pair["base"][key] for pair in rows for key in ("pictures", "packets", "seeks")):
            verdict = "seek_storm_closed"
    elif head == "seek_storm_candidate" and states.get("base") == "seek_storm_candidate":
        verdict = "seek_storm_persists"
    return dict(regimes=states, verdict=verdict)


def decode_ceiling(rows, arm):
    """Optimistic process speed if timed decoder calls vanished and all other work stayed fixed."""
    estimates = []
    for pair in rows:
        elapsed = pair[arm]["process_ns"]
        decode = pair[arm].get("decode_ns", 0)
        if not 0 < decode < elapsed:
            return None
        estimates.append(elapsed / (elapsed - decode))
    return median(estimates)


def abba(rows):
    if [tuple(pair) for pair in rows] != [("base", "head"), ("head", "base")] * 5:
        raise ValueError("expected five complete ABBA blocks")
    demand = {(r["output"], r["requested_positions"]) for pair in rows for r in pair.values()}
    if len(demand) != 1:
        raise ValueError("different output or demand")
    metrics = {}
    for key in ("process_ns", "wall_seconds", "pictures", "packets"):
        if any(not math.isfinite(r[key]) or r[key] <= 0 for pair in rows for r in pair.values()):
            raise ValueError(f"invalid {key}")
        blocks = []
        for i in range(0, len(rows), 2):
            a, b = rows[i:i+2]
            blocks.append((a["base"][key] + b["base"][key]) / (a["head"][key] + b["head"][key]))
        orders = {first: median(pair["base"][key] / pair["head"][key] for pair in rows
                                if next(iter(pair)) == first) for first in ("base", "head")}
        metrics[key] = dict(blocks=blocks, median=median(blocks), by_first=orders)
    # The smaller order median prevents one launch order from carrying the claim.
    floor = min(min(metrics[k]["median"], *metrics[k]["by_first"].values())
                for k in ("process_ns", "wall_seconds"))
    ceilings = {arm: decode_ceiling(rows, arm) for arm in ("base", "head")}
    return dict(base_over_head=metrics, model_remove_timed_decode=ceilings,
                tenfold_both_clocks_and_orders=floor >= 10, order_floor=floor)


def probe(path):
    info = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=codec_name,pix_fmt,width,height,avg_frame_rate,time_base,color_range,color_space,color_transfer,color_primaries:"
        "packet=pts,flags", "-of", "json", path], timeout=120))
    stream, = info["streams"]
    packets = sorted(info["packets"], key=lambda p: p["pts"])
    rate, tick = Fraction(stream["avg_frame_rate"]), Fraction(stream["time_base"])
    if rate <= 0 or tick <= 0 or not packets:
        raise ValueError("invalid video clock")
    times = [p["pts"] * tick for p in packets]
    if any((t - times[0]) * rate != i for i, t in enumerate(times)):
        raise ValueError("expected a constant presentation cadence")
    return stream, times, [i for i, p in enumerate(packets) if "K" in p["flags"]]


def check_overlay(hashes, prefix, generated):
    if hashes[:len(prefix)] != prefix:
        raise ValueError("different pictures in the short and long raw prefixes")
    if len(hashes) != len(generated) or hashes == generated:
        raise ValueError("missing or invisible source overlay")


def verify(movie, source, frames, artwork=None, control=False):
    stream, times, _ = probe(movie)
    if len(times) != frames or times[0] != 0 or Fraction(stream["avg_frame_rate"]) != Fraction(source["avg_frame_rate"]):
        raise ValueError("wrong output timeline")
    geometry = SCENES[artwork] if artwork else (source["width"], source["height"])
    video, hashes = decode(movie, geometry, "raw" if artwork else "h264", artwork == "alpha")
    if len(hashes) != frames or (not control and len(set(hashes)) < 2):
        raise ValueError("incomplete or frozen output, use moving footage")
    if artwork == "alpha":
        alpha = subprocess.check_output(["ffmpeg", "-v", "error", "-xerror", "-i", movie, "-map", "0:v:0",
                                         "-vf", "alphaextract", "-fps_mode", "passthrough", "-pix_fmt", "gray",
                                         "-f", "rawvideo", "-"], timeout=180)
        if len(alpha) != frames * geometry[0] * geometry[1] or min(alpha) == max(alpha):
            raise ValueError("missing or constant alpha plane")
    return dict(video=video, color={k: v for k, v in stream.items() if k.startswith("color_")},
                frames_sha256=hashes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("base", nargs="?", type=Path)
    parser.add_argument("head", type=Path)
    parser.add_argument("results", type=Path)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--repeat", type=int, default=5)
    parser.add_argument("--abba", action="store_true",
                        help="run five ABBA blocks per case and compare both process and export clocks")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--long-gop", action="store_true",
                       help="compare two 600-frame GOPs with separate reads of each interval")
    modes.add_argument("--scenes", action="store_true", help="also measure six generated controls and file-backed overlays")
    args = parser.parse_args()
    if min(args.threads, args.repeat) < 1:
        parser.error("expected positive threads and repeat")
    if args.abba and (args.repeat != 5 or args.base is None):
        parser.error("--abba requires a baseline and exactly five blocks, omit --repeat")
    trials = 10 if args.abba else args.repeat
    source = args.source.resolve(strict=True)
    binaries = {k: getattr(args, k).resolve(strict=True) for k in ("base", "head") if getattr(args, k)}
    ids = {k: digest(v) for k, v in binaries.items()}
    if ids.get("base") == ids["head"]:
        parser.error("expected distinct builds")
    source_id = digest(source)
    stream, times, sync = probe(source)
    if len(times) < 300 or not sync or sync[0] != 0:
        parser.error("need at least 300 frames starting on a sync sample")
    if args.long_gop and (len(times) < 1200 or [k for k in sync if k < 1200] != [0, 600]):
        parser.error("expected sync samples at only 0 and 600 in the first 1200 frames")
    if args.scenes and (Fraction(stream["avg_frame_rate"]) < Fraction(24000, 1001) or times[0] != 0):
        parser.error("scene witnesses need zero-based moving footage at 24000/1001 fps or higher")
    cases = GOP_CASES if args.long_gop else (CASES | SCENE_CASES if args.scenes else CASES)
    env = job_env(args.threads)
    with args.results.open("x") as out:
        def emit(**data):
            print(json.dumps(data, allow_nan=False), file=out, flush=True)

        emit(binary_sha256=ids, source_sha256=source_id, source=stream, sync_frames=sync,
             threads=args.threads, repeats=trials, abba=args.abba, cases=cases, driver_sha256=digest(Path(__file__)),
             thresholds=dict(near_unit=NEAR_UNIT, excess=EXCESS, seeks_per_added_position=RESTART_RATE))
        summary, controls, suffixes, decisions = {}, {}, {}, {}
        separate, pictures = {}, {}
        linear = None
        comparisons = {}
        for index, (scene, spans) in enumerate(cases.items()):
            artwork = scene.split("-")[0] if scene in SCENE_CASES else None
            control = scene.endswith("-control")
            flags = ["--control" if control else "--scene", artwork] if artwork else []
            reference, rows = None, []
            for rep in range(trials):
                pair = {}
                order = list(binaries) if (rep + (0 if args.abba else index)) % 2 == 0 else list(reversed(binaries))
                for arm in order:
                    exe = binaries[arm]
                    with tempfile.TemporaryDirectory(dir=args.results.parent) as tmp:
                        dest = Path(tmp) / "job"
                        if digest(exe) != ids[arm] or digest(source) != source_id:
                            raise ValueError("input changed during comparison")
                        started = time.monotonic_ns()
                        raw = subprocess.check_output([exe, source, dest, *flags, *spans], text=True, env=env, timeout=900)
                        elapsed = time.monotonic_ns() - started
                        row = counters(raw, spans, artwork, control)
                        if elapsed < row["wall_seconds"] * 1e9:
                            raise ValueError("process interval shorter than the enclosed export")
                        row["process_ns"] = elapsed
                        movie = dest / ("export.mov" if artwork else "export.mp4")
                        verified = verify(movie, stream, row["output"], artwork, control)
                        if artwork:
                            row.update(scene_class=artwork, mode="generated" if control else "overlay")
                            hashes = verified["frames_sha256"]
                            if control:
                                pictures[artwork, "control"] = hashes
                            elif scene.endswith("-short"):
                                pictures[artwork, "short"] = hashes
                            else:
                                check_overlay(hashes, pictures[artwork, "short"], pictures[artwork, "control"])
                        if scene == "linear":
                            linear = verified["frames_sha256"]
                        if scene == "simultaneous" and verified["frames_sha256"] == linear:
                            raise ValueError("second source position has no visible effect")
                        if args.long_gop:
                            group, kind = scene.split("-")
                            hashes = verified["frames_sha256"]
                            if kind == "split":
                                if hashes in (pictures[group, "left"], pictures[group, "right"]):
                                    raise ValueError("split is indistinguishable from a single read")
                                row.update(relative_work(row, separate[group, "left", arm, rep],
                                                         separate[group, "right", arm, rep]))
                            else:
                                separate[group, kind, arm, rep] = row
                                pictures[group, kind] = hashes
                        if reference is None:
                            reference = verified
                            emit(scene=scene, spans=spans, reference=reference)
                        elif verified != reference:
                            raise ValueError(f"{scene} {arm} trial {rep}: changed video metadata or decoded samples")
                        if scene.endswith("-short"):
                            controls[scene.removesuffix("-short"), arm, rep] = row
                        elif (scene, arm, rep) in controls:
                            row.update(marginal(controls[scene, arm, rep], row))
                        emit(scene=scene, arm=arm, rep=rep, movie_sha256=digest(movie), **row)
                        pair[arm] = row
                rows.append(pair)
            if args.abba and not control:
                comparisons[scene] = abba(rows)
            summary[scene] = {arm: {k: median(pair[arm][k] for pair in rows) if rows[0][arm][k] is not None else None
                                    for k in ("pictures_per_output", "pictures_per_position", "packets_per_output",
                                              "packets_per_position", "seeks")}
                              for arm in binaries}
            if scene.endswith("-split"):
                for arm in binaries:
                    for key in ("pictures_vs_separate", "packets_vs_separate"):
                        summary[scene][arm][key] = median(pair[arm][key] for pair in rows)
            if control:
                decisions[scene] = dict(verdict="no_video_demand")
            if scene + "-short" in cases:
                decisions[scene] = decision(rows)
                suffixes[scene] = {}
                for arm in binaries:
                    suffixes[scene][arm] = {}
                    for key in ("pictures_per_added_position", "packets_per_added_position", "seeks_per_added_position"):
                        values = [pair[arm][key] for pair in rows]
                        suffixes[scene][arm][key] = None if None in values else median(values)
        if digest(source) != source_id or any(digest(exe) != ids[arm] for arm, exe in binaries.items()):
            raise ValueError("input changed during comparison")
        emit(complete=True, medians=summary, marginal_medians=suffixes, matched_abba=comparisons, decisions=decisions)


if __name__ == "__main__":
    main()
