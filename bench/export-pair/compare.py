"""Compare complete, matched decoded CPU export samples and label every missing or changed case."""
import argparse
import json
import math
from pathlib import Path
from statistics import geometric_mean, median
import sys

from run import add_suite_args, selected_cases


def summarize(rows, cases, baseline, candidate, repeat):
    grouped = {}
    identities = {}
    thread_counts = set()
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
        thread_counts.add(row["threads"])
        grouped[key] = row
    if len(thread_counts) > 1 or any(type(n) is not int or n <= 0 for n in thread_counts):
        raise ValueError("unmatched or invalid thread counts")
    if baseline == candidate or (baseline in identities and identities[baseline] == identities.get(candidate)):
        raise ValueError("identical binaries")
    for case in cases:
        pairs = [[grouped.get((s, case, i)) for i in range(repeat)] for s in (baseline, candidate)]
        all_rows = pairs[0] + pairs[1]
        if any(r is None or "error" in r for r in all_rows):
            yield case, "INCOMPLETE", None
            continue
        ref = all_rows[0]
        if any(r["video"] != ref["video"] or r["frames_sha256"] != ref["frames_sha256"]
               or len(r["frames_sha256"]) != case[-1] for r in all_rows):
            yield case, "DECODE_CHANGED", None
            continue
        if case[0] != "hidden" and len(set(ref["frames_sha256"])) < 2:
            yield case, "STATIC_OUTPUT", None
            continue
        for metric in ("wall_s", "process_s", "max_rss_kib"):
            if any(type(r.get(metric)) not in (int, float) or not math.isfinite(r[metric])
                   or r[metric] <= 0 for r in all_rows):
                raise ValueError(f"invalid {metric}")
        same = len({r["file_sha256"] for r in all_rows}) == 1
        yield case, "FILE_MATCH" if same else "PIXEL_MATCH", pairs


def paired_ratios(pairs):
    return {metric: median(a[metric] / b[metric] for a, b in zip(*pairs, strict=True))
            for metric in ("wall_s", "process_s", "max_rss_kib")}


def delivery_metrics(pairs):
    """Include startup and pair spread so a noisy short export is visible."""
    if any(type(r.get("size")) is not int or r["size"] <= 0 for group in pairs for r in group):
        raise ValueError("invalid output size")
    times = [median(r["process_s"] for r in group) * 1000 for group in pairs]
    ratios = [a["process_s"] / b["process_s"] for a, b in zip(*pairs, strict=True)]
    growth = max(b["size"] / a["size"] for a, b in zip(*pairs, strict=True))
    return (*times, min(ratios), max(ratios), growth)


def demo_verdict(status, pairs):
    if status != "FILE_MATCH" or pairs is None:
        return "REJECT"
    if len(pairs[0]) < 5:
        return "SCREEN"
    if paired_ratios(pairs)["wall_s"] < 1.10:
        return "KILLED"
    if max(r["max_rss_kib"] for r in pairs[1]) > max(r["max_rss_kib"] for r in pairs[0]):
        return "RSS_REGRESSION"
    return "PASS"


def aggregate(verdicts):
    # One vote per complete case. No subset scores when a decoder or trial failed.
    if not verdicts or any(pairs is None for _, _, pairs in verdicts):
        return {}
    scores = [(case, paired_ratios(pairs)) for case, _, pairs in verdicts]
    result = {}
    for metric in scores[0][1]:
        worst, ratios = min(scores, key=lambda item: item[1][metric])
        result[metric] = (geometric_mean(r[metric] for _, r in scores), worst, ratios[metric])
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", type=Path)
    parser.add_argument("baseline")
    parser.add_argument("candidate")
    parser.add_argument("--repeat", type=int, default=3)
    add_suite_args(parser)
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("expected at least one measurement")
    cases = selected_cases(args)
    rows = [json.loads(line) for line in args.receipts.read_text().splitlines()]
    verdicts = list(summarize(rows, cases, args.baseline, args.candidate, args.repeat))
    columns = "base_ms head_ms paired_speedup base_peak_MiB head_peak_MiB process_ratio rss_ratio"
    if args.delivery or args.demo_window:
        columns += " base_process_ms head_process_ms process_ratio_min process_ratio_max max_head_over_base_bytes"
    print("scene codec width height frames verdict", columns)
    for case, status, pairs in verdicts:
        if pairs is None:
            print(*case, status, *(["-"] * len(columns.split())))
            continue
        times = [median(r["wall_s"] * 1000 for r in group) for group in pairs]
        ratios = paired_ratios(pairs)
        peaks = [max(r["max_rss_kib"] for r in group) / 1024 for group in pairs]
        metrics = [*times, ratios["wall_s"], *peaks, ratios["process_s"], ratios["max_rss_kib"]]
        if args.delivery or args.demo_window:
            metrics.extend(delivery_metrics(pairs))
        print(*case, status, *(f"{number:.3f}" for number in metrics))
    if args.demo_window:
        print("Diagnostic window only. Full intro gate withheld.")
        return int(any(pairs is None for _, _, pairs in verdicts))
    if args.demo:
        (_, status, pairs), = verdicts
        verdict = demo_verdict(status, pairs)
        print("cold demo H.264", verdict)
        return int(verdict != "PASS")
    summary = aggregate(verdicts)
    if not summary:
        print("Aggregate withheld due to incomplete or changed output")
        return 1
    print("cases", len(cases), "repeats", args.repeat, "screen" if args.repeat < 5 else "paired")
    for metric, (mean, worst, ratio) in summary.items():
        print(metric, "geomean", f"{mean:.4f}", "worst", *worst, f"{ratio:.4f}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
