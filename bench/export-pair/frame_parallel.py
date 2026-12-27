"""Bounded Linux cold raw screen for the existing CPU frame scheduler."""
import argparse
import json
import math
from pathlib import Path
from statistics import median
from typing import NamedTuple

import run

CASES = [(scene, "raw", 320, 180, 8) for scene in run.SCENES]
# The driver starts at frame 12. Through frame 19 the moving solid
# still fills its matte. These are static controls, not transition tests.
STATIC = {"hidden", "matte", "matte-screen", "matte-blur"}
CAPS = (1, 2, None)
RSS_KIB = 384 * 1024
LIMIT = ("prlimit", f"--as={768 << 20}", "--")


class Score(NamedTuple):
    render_one_over_two: float
    render_default_over_two: float
    process_one_over_two: float
    process_default_over_two: float
    render_ms_two: float
    job_ms_two: float
    process_ms_two: float
    render_over_job_two: float
    peak_mib_two: float
    rss_two_over_default: float


def schedule():
    for i, case in enumerate(CASES):
        for rep in range(2):
            for cap in CAPS[::1 if (i + rep) % 2 == 0 else -1]:
                yield case, rep, cap


def collect(exe, path):
    sha = run.digest(exe)
    with path.open("x") as log:
        for case, rep, cap in schedule():
            env = {} if cap is None else {"EFFECTCRAFT_CPU_INFLIGHT": str(cap)}
            row = run.measure(exe, case, path.parent, 4, overrides=env, prefix=LIMIT)
            row.update(case=case, rep=rep, cap=cap, sha256=sha, threads=4)
            print(json.dumps(row), file=log, flush=True)
            if row["max_rss_kib"] > RSS_KIB:
                raise ValueError(f"{case}: RSS limit exceeded")


def compare(rows):
    # Receipt order is part of the experiment. Never score a surviving subset.
    if len({r["sha256"] for r in rows}) != 1:
        raise ValueError("expected one binary")
    groups = {}
    for row, key in zip(rows, schedule(), strict=True):
        case, rep, cap = key
        if (tuple(row["case"]), row["rep"], row["cap"]) != key or row["threads"] != 4:
            raise ValueError(f"unexpected sample, expected {key}")
        for field in ("render_s", "wall_s", "process_s", "max_rss_kib", "size"):
            if not math.isfinite(row[field]) or row[field] <= 0:
                raise ValueError(f"invalid {field}")
        if row["max_rss_kib"] > RSS_KIB:
            raise ValueError(f"{case}: RSS limit exceeded")
        group = groups.setdefault(case, {})
        ref = next(iter(group.values()), row)
        hashes = row["frames_sha256"]
        if (len(hashes) != case[-1] or ((len(set(hashes)) == 1) != (case[0] in STATIC))
                or any(row[k] != ref[k] for k in ("video", "frames_sha256", "size"))):
            raise ValueError(f"{case}: invalid or changed output")
        group[rep, cap] = row

    scores = {}
    for case, group in groups.items():
        def speed(base, field):
            return median(group[i, base][field] / group[i, 2][field] for i in range(2))

        def peak(cap):
            return max(group[i, cap]["max_rss_kib"] for i in range(2))

        scores[case[0]] = Score(
            *(speed(c, field) for field in ("render_s", "process_s") for c in (1, None)),
            *(1000 * median(group[i, 2][field] for i in range(2))
              for field in ("render_s", "wall_s", "process_s")),
            median(group[i, 2]["render_s"] / group[i, 2]["wall_s"] for i in range(2)),
            peak(2) / 1024, peak(2) / peak(None),
        )
    return scores


def killed(scores):
    return (median(v.render_one_over_two for v in scores.values()) < 1.15
            or median(v.render_default_over_two for v in scores.values()) < 1.15
            or any(v.rss_two_over_default > 1.05 for v in scores.values()))


def summarize(rows):
    scores = compare(rows)
    print("scene output", *Score._fields)
    for scene, values in scores.items():
        print(scene, "static" if scene in STATIC else "moving", *(f"{x:.3f}" for x in values))
    medians = list(map(median, zip(*scores.values())))
    print("median all", *(f"{x:.3f}" for x in medians))
    if killed(scores):
        print("KILLED")
    else:
        print("Retest on a controlled host")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    parser.add_argument("--collect", type=Path, help="stock export-pair binary")
    args = parser.parse_args()
    if args.collect:
        collect(args.collect.resolve(strict=True), args.results)
    with args.results.open() as log:
        summarize(list(map(json.loads, log)))


if __name__ == "__main__":
    main()
