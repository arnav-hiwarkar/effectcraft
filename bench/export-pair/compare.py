"""Compare complete, matched decoded CPU export samples and label every missing or changed case."""
import argparse
import json
import math
from pathlib import Path
from statistics import median
import sys

from run import FULL, SMOKE


def summarize(rows, cases, baseline, candidate, repeat):
    grouped = {}
    identities = {}
    for row in rows:
        side = row["binary"]
        if side not in (baseline, candidate):
            continue
        case = tuple(row["case"])
        key = (side, case, row["rep"])
        if key in grouped or not 0 <= row["rep"] < repeat or case not in cases:
            raise ValueError(f"duplicate or unexpected sample {key}")
        if identities.setdefault(side, row["sha256"]) != row["sha256"]:
            raise ValueError(f"binary changed for {side}")
        grouped[key] = row
    if baseline == candidate or (baseline in identities and identities[baseline] == identities.get(candidate)):
        raise ValueError("identical binaries")
    for case in cases:
        pairs = [[grouped.get((s, case, i)) for i in range(repeat)] for s in (baseline, candidate)]
        all_rows = pairs[0] + pairs[1]
        if any(r is None or "error" in r for r in all_rows):
            yield case, "INCOMPLETE", None
            continue
        if len({r["threads"] for r in all_rows}) != 1:
            raise ValueError("unmatched thread counts")
        ref = all_rows[0]
        if any(r["video"] != ref["video"] or r["frames_sha256"] != ref["frames_sha256"]
               or len(r["frames_sha256"]) != case[-1] for r in all_rows):
            yield case, "DECODE_CHANGED", None
            continue
        if case[0] != "hidden" and len(set(ref["frames_sha256"])) < 2:
            yield case, "STATIC_OUTPUT", None
            continue
        if any(not math.isfinite(r["wall_s"]) or r["wall_s"] <= 0 for r in all_rows):
            raise ValueError("invalid wall time")
        same = len({r["file_sha256"] for r in all_rows}) == 1
        yield case, "FILE_MATCH" if same else "PIXEL_MATCH", pairs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", type=Path)
    parser.add_argument("baseline")
    parser.add_argument("candidate")
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--full", action="store_true")
    parser.add_argument("--codecs-only", action="store_true")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("expected at least one measurement")
    cases = FULL if args.full else SMOKE
    if args.codecs_only:
        cases = [case for case in cases if case[1] != "raw"]
    rows = [json.loads(line) for line in args.receipts.read_text().splitlines()]
    failed = False
    print("scene codec width height frames verdict base_ms head_ms paired_speedup base_peak_MiB head_peak_MiB")
    for case, status, pairs in summarize(rows, cases, args.baseline, args.candidate, args.repeat):
        if pairs is None:
            failed = True
            print(*case, status, "- - - - -")
            continue
        times = [median(r["wall_s"] * 1000 for r in group) for group in pairs]
        ratio = median(a["wall_s"] / b["wall_s"] for a, b in zip(*pairs))
        peaks = [max(r["max_rss_kib"] for r in group) / 1024 for group in pairs]
        print(*case, status, *(f"{number:.3f}" for number in [*times, ratio, *peaks]))
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
