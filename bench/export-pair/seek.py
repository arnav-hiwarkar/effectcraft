"""Pair the file-backed seek_census example on one 300-picture CFR source."""
import argparse
import csv
from fractions import Fraction
import json
import math
import os
from pathlib import Path
import subprocess
import tempfile

from run import decode, digest, job_env


# Keep the short and long windows at the same offset. Measure the additional
# work for the suffix independently of the cost of reaching frame 180.
CASES = {
    "linear": ("0:120",),
    "trim-short": ("180:30",),
    "trim": ("180:120",),
    "edits": ("0:37", "180:29", "50:54"),
    "dual-short": ("0+180:30",),
    "dual": ("0+180:120",),
}
COUNTERS = ("output", "pictures", "packets", "seeks", "hits", "misses", "evictions")


def demand(spans):
    output = positions = 0
    for span in spans:
        starts, length = span.split(":")
        output += int(length)
        # Count distinct source positions requested at the same instant.
        positions += len(set(map(int, starts.split("+")))) * int(length)
    return output, positions


def counters(text, spans):
    rows = list(csv.DictReader(text.strip().splitlines()))
    if len(rows) != 1 or None in rows[0]:
        raise ValueError("expected one seek_census record")
    record, = rows
    values = {key: int(record[key]) for key in COUNTERS}
    wall = float(record["wall_seconds"])
    output, positions = demand(spans)
    if (values["output"] != output or min(values.values()) < 0 or not values["pictures"]
            or not values["packets"] or not math.isfinite(wall) or wall <= 0):
        raise ValueError(f"incomplete or uninstrumented export: {record}")
    for key in ("pictures", "packets"):
        per_output = values[key] / output
        if not math.isclose(per_output, float(record[key + "_per_output"]), abs_tol=0.00000051, rel_tol=0):
            raise ValueError("inconsistent per-output counters")
        values[key + "_per_output"] = per_output
        values[key + "_per_position"] = values[key] / positions
    return dict(values, wall_seconds=wall, positions=positions)


def suffix(short, long):
    """Differences between cold jobs are estimates, never exact frame traces."""
    positions = long["positions"] - short["positions"]
    if positions <= 0:
        raise ValueError("expected a longer observation of the same timeline")
    result = {}
    for key in ("pictures", "packets"):
        delta = long[key] - short[key]
        # Scheduling, lookahead or a different export plan can make this
        # negative. Do not report that as zero decoder work.
        result[key + "_per_added_position"] = delta / positions if delta >= 0 else None
    return result


def timeline(movie, count, rate=None):
    raw = subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_packets",
        "-show_entries", "stream=width,height,codec_name,time_base,avg_frame_rate:packet=pts,duration,flags",
        "-of", "json", movie,
    ], timeout=120)
    data = json.loads(raw)
    stream, = data["streams"]
    tick = Fraction(stream["time_base"])
    fps = Fraction(stream["avg_frame_rate"])
    packets = sorted(data["packets"], key=lambda p: int(p["pts"]))
    if len(packets) != count or fps <= 0 or tick <= 0 or (rate is not None and fps != rate):
        raise ValueError("unexpected packet count or cadence")
    sync = []
    for i, packet in enumerate(packets):
        # One sample per frame, zero-origin CFR. Compare in presentation
        # order even when packet delivery is reordered by the codec.
        if int(packet["pts"]) * tick * fps != i or int(packet["duration"]) * tick * fps != 1:
            raise ValueError(f"nonuniform presentation at frame {i}")
        if "K" in packet["flags"]:
            sync.append(i)
    if not sync or sync[0] != 0:
        raise ValueError("first picture is not marked for random access")
    return stream, fps, sync


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    parser.add_argument("source", type=Path)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--repeat", type=int, default=3)
    args = parser.parse_args()
    if min(args.threads, args.repeat) < 1:
        parser.error("positive threads and repeats required")
    source = args.source.resolve(strict=True)
    paths = [p.resolve(strict=True) for p in (args.baseline, args.candidate)]
    identities = [digest(p) for p in paths]
    if identities[0] == identities[1]:
        parser.error("expected two different seek_census binaries")
    source_sha = digest(source)
    info, rate, sync = timeline(source, 300)
    if sync == [0]:
        regime = "single-sync"
    elif len(sync) == 300:
        regime = "all-sync"
    else:
        parser.error("expected one sync sample or an all-sync control")
    size = info["width"], info["height"]
    if any(v % 2 for v in size):
        parser.error("expected even input geometry for AVC")
    references = {}
    with args.results.open("x") as out:
        for rep in range(args.repeat):
            short = {}
            for index, (name, spans) in enumerate(CASES.items()):
                for side in ((0, 1) if (index + rep) % 2 == 0 else (1, 0)):
                    exe = paths[side]
                    row = dict(case=name, spans=spans, rep=rep, arm=("base", "head")[side],
                               binary_sha256=identities[side], source_sha256=source_sha,
                               source=info, regime=regime, sync=sync, threads=args.threads, load=os.getloadavg())
                    try:
                        if digest(exe) != identities[side] or digest(source) != source_sha:
                            raise ValueError("input or binary changed during the experiment")
                        with tempfile.TemporaryDirectory(dir=args.results.parent) as work:
                            directory = Path(work).resolve() / "output"
                            report = subprocess.check_output([exe, source, directory, *spans], text=True,
                                                             env=job_env(args.threads), timeout=900)
                            row.update(counters(report, spans))
                            movie = directory / "export.mp4"
                            timeline(movie, row["output"], rate)
                            video, hashes = decode(movie, size, "h264", False)
                            row.update(video=video, frames_sha256=hashes, file_sha256=digest(movie))
                            if len(hashes) != row["output"] or len(set(hashes)) < 2:
                                raise ValueError("missing pictures or a stationary witness")
                            if name == "dual" and hashes == references["linear"][1]:
                                raise ValueError("second source position has no visible effect")
                            if references.setdefault(name, (video, hashes)) != (video, hashes):
                                raise ValueError("decoded output changed across arms or repeats")
                        if name.endswith("-short"):
                            short[side, name[:-6]] = row
                        elif (side, name) in short:
                            row["suffix_estimate"] = suffix(short[side, name], row)
                    except (OSError, KeyError, TypeError, ValueError, ZeroDivisionError, subprocess.SubprocessError) as error:
                        print(json.dumps(dict(row, error=str(error))), file=out, flush=True)
                        raise
                    print(json.dumps(row, allow_nan=False), file=out, flush=True)
        print(json.dumps(dict(complete=True, pairs=len(CASES) * args.repeat)), file=out)


if __name__ == "__main__":
    main()
