"""Compare two seek_census builds on one constant-rate source, one process per arm."""
import argparse
import csv
from fractions import Fraction
import json
import math
from pathlib import Path
from statistics import median
import subprocess
import tempfile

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


def counters(output, spans):
    row, = csv.DictReader(output.splitlines())
    counts = {k: int(row[k]) for k in ("output", "pictures", "packets", "seeks", "hits", "misses", "evictions")}
    frames = sum(int(s.split(":")[1]) for s in spans)
    demand = sum(int(s.split(":")[1]) * len(set(map(int, s.split(":")[0].split("+")))) for s in spans)
    if counts["output"] != frames or min(counts.values()) < 0 or not counts["pictures"]:
        raise ValueError("incomplete export or invalid decoder counters")
    wall = float(row["wall_seconds"])
    if not math.isfinite(wall) or wall <= 0:
        raise ValueError("invalid export wall time")
    return dict(**counts, requested_positions=demand, pictures_per_output=counts["pictures"] / frames,
                pictures_per_position=counts["pictures"] / demand, packets_per_output=counts["packets"] / frames,
                packets_per_position=counts["packets"] / demand, wall_seconds=wall)


def marginal(short, long):
    """Estimate incremental decoder work after paying the same initial seek."""
    extra = long["requested_positions"] - short["requested_positions"]
    if extra <= 0:
        raise ValueError("expected additional requested pictures")
    # Separate exports may select different plans or have different lookahead.
    # A negative difference is inconclusive, never a zero-cost suffix.
    return {key + "_per_added_position": (long[key] - short[key]) / extra if long[key] >= short[key] else None
            for key in ("pictures", "packets")}


def probe(path):
    info = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=width,height,avg_frame_rate,time_base,color_range,color_space,color_transfer,color_primaries:"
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


def verify(movie, source, frames):
    stream, times, _ = probe(movie)
    if len(times) != frames or times[0] != 0 or Fraction(stream["avg_frame_rate"]) != Fraction(source["avg_frame_rate"]):
        raise ValueError("wrong output timeline")
    video, hashes = decode(movie, (source["width"], source["height"]), "h264", False)
    if len(hashes) != frames or len(set(hashes)) < 2:
        raise ValueError("incomplete or frozen output, use moving footage")
    return dict(video=video, color={k: v for k, v in stream.items() if k.startswith("color_")},
                frames_sha256=hashes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("source", "base", "head", "results"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--repeat", type=int, default=5)
    parser.add_argument("--long-gop", action="store_true",
                        help="compare two 600-frame GOPs with separate reads of each interval")
    args = parser.parse_args()
    if min(args.threads, args.repeat) < 1:
        parser.error("expected positive threads and repeat")
    source = args.source.resolve(strict=True)
    binaries = {k: getattr(args, k).resolve(strict=True) for k in ("base", "head")}
    ids = {k: digest(v) for k, v in binaries.items()}
    if ids["base"] == ids["head"]:
        parser.error("expected distinct builds")
    source_id = digest(source)
    stream, times, sync = probe(source)
    if len(times) < 300 or not sync or sync[0] != 0:
        parser.error("need at least 300 frames starting on a sync sample")
    if args.long_gop and (len(times) < 1200 or [k for k in sync if k < 1200] != [0, 600]):
        parser.error("expected sync samples at only 0 and 600 in the first 1200 frames")
    cases = GOP_CASES if args.long_gop else CASES
    env = job_env(args.threads)
    with args.results.open("x") as out:
        def emit(**data):
            print(json.dumps(data, allow_nan=False), file=out, flush=True)

        emit(binary_sha256=ids, source_sha256=source_id, source=stream, sync_frames=sync,
             threads=args.threads, repeats=args.repeat, cases=cases)
        summary, controls, suffixes = {}, {}, {}
        separate, pictures = {}, {}
        linear = None
        for index, (scene, spans) in enumerate(cases.items()):
            reference, rows = None, []
            for rep in range(args.repeat):
                pair = {}
                order = ("base", "head") if (index + rep) % 2 == 0 else ("head", "base")
                for arm in order:
                    exe = binaries[arm]
                    with tempfile.TemporaryDirectory(dir=args.results.parent) as tmp:
                        dest = Path(tmp) / "job"
                        if digest(exe) != ids[arm] or digest(source) != source_id:
                            raise ValueError("input changed during comparison")
                        raw = subprocess.check_output([exe, source, dest, *spans], text=True, env=env, timeout=900)
                        row = counters(raw, spans)
                        movie = dest / "export.mp4"
                        verified = verify(movie, stream, row["output"])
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
            summary[scene] = {arm: {k: median(pair[arm][k] for pair in rows)
                                    for k in ("pictures_per_output", "pictures_per_position", "packets_per_output",
                                              "packets_per_position", "seeks")}
                              for arm in binaries}
            if scene.endswith("-split"):
                for arm in binaries:
                    for key in ("pictures_vs_separate", "packets_vs_separate"):
                        summary[scene][arm][key] = median(pair[arm][key] for pair in rows)
            if scene + "-short" in cases:
                suffixes[scene] = {}
                for arm in binaries:
                    suffixes[scene][arm] = {}
                    for key in ("pictures_per_added_position", "packets_per_added_position"):
                        values = [pair[arm][key] for pair in rows]
                        suffixes[scene][arm][key] = None if None in values else median(values)
        if digest(source) != source_id or any(digest(exe) != ids[arm] for arm, exe in binaries.items()):
            raise ValueError("input changed during comparison")
        emit(complete=True, medians=summary, marginal_medians=suffixes)


if __name__ == "__main__":
    main()
