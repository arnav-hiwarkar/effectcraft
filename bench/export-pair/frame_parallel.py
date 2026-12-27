"""Bounded Linux cold raw screen for the existing CPU frame scheduler."""
import argparse
import json
import math
from pathlib import Path
from statistics import median

import run

CASES = [(scene, "raw", 320, 180, 8) for scene in run.SCENES]
CAPS = (1, 2, None)
RSS_KIB = 384 * 1024
LIMIT = ("prlimit", f"--as={768 << 20}", "--")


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
        if (len(hashes) != case[-1] or (case[0] != "hidden" and len(set(hashes)) < 2)
                or any(row[k] != ref[k] for k in ("video", "frames_sha256", "size"))):
            raise ValueError(f"{case}: invalid or changed output")
        group[rep, cap] = row

    scores = {}
    for case, group in groups.items():
        def speed(base, field):
            return median(group[i, base][field] / group[i, 2][field] for i in range(2))

        def peak(cap):
            return max(group[i, cap]["max_rss_kib"] for i in range(2))

        scores[case[0]] = (
            *(speed(c, field) for field in ("render_s", "process_s") for c in (1, None)),
            median(group[i, 2]["render_s"] / group[i, 2]["wall_s"] for i in range(2)),
            peak(2) / peak(None),
        )
    return scores


def summarize(rows):
    scores = compare(rows)
    print("scene render_1/2 render_default/2 process_1/2 process_default/2 render/job_2 rss_2/default")
    for scene, values in scores.items():
        print(scene, *(f"{x:.3f}" for x in values))
    medians = list(map(median, zip(*scores.values())))
    print("median", *(f"{x:.3f}" for x in medians))
    if min(medians[:2]) < 1.15 or any(v[-1] > 1.05 for v in scores.values()):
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
