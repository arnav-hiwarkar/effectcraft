"""Compare complete, matched decoded CPU export samples and label every missing or changed case."""
import argparse
import json
import math
from pathlib import Path
from statistics import geometric_mean, median
import sys

from run import CPU_FIELDS, SWAP_FIELDS, add_suite_args, selected_cases, valid_sha256


def host_failure(delta):
    if not isinstance(delta, dict) or any(
            type(delta.get(k)) is not int or delta[k] < 0 for k in CPU_FIELDS + SWAP_FIELDS):
        return "INVALID_HOST_COUNTERS"
    total = sum(delta[k] for k in CPU_FIELDS)
    if not total:
        return "NO_CPU_TICKS"
    if any(delta[k] for k in SWAP_FIELDS):
        return "SWAP"
    if 100 * delta["steal"] > 3 * total:
        return "STEAL"
    return None


def valid_mac_usage(row):
    usage = row.get("mac_usage")
    if not isinstance(usage, dict):
        return False
    for key in ("minor_faults", "major_faults", "voluntary_switches", "involuntary_switches"):
        if type(usage.get(key)) is not int or usage[key] < 0:
            return False
    rss = usage.get("max_rss_bytes")
    if type(rss) is not int or rss <= 0 or (rss + 1023) // 1024 != row.get("max_rss_kib"):
        return False
    times = (usage.get("user_s"), usage.get("system_s"), row.get("cpu_s"))
    return (all(type(t) in (int, float) and 0 <= t < math.inf for t in times)
            and times[0] + times[1] == times[2] > 0)


def summarize(rows, cases, baseline, candidate, repeat, *, host_counters=False, mac_counters=False):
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
        if not valid_sha256(row.get("sha256")):
            raise ValueError(f"invalid binary SHA-256 for {side}")
        if identities.setdefault(side, row["sha256"]) != row["sha256"]:
            raise ValueError(f"binary changed for {side}")
        thread_counts.add(row["threads"])
        grouped[key] = row
        mac_counters |= "mac_usage" in row
        host_counters |= "host_delta" in row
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
        # Matching placeholders in replayed receipts are not evidence of identity.
        if any(not valid_sha256(r.get("file_sha256"))
               or not isinstance(r.get("frames_sha256"), list)
               or not all(map(valid_sha256, r["frames_sha256"])) for r in all_rows):
            yield case, "INVALID_DIGEST", None
            continue
        ref = all_rows[0]
        if any("video" not in r or r["video"] != ref["video"]
               or r["frames_sha256"] != ref["frames_sha256"]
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
        # Never discard a noisy repetition and score the survivors.
        if mac_counters and not all(map(valid_mac_usage, all_rows)):
            yield case, "INVALID_MAC_COUNTERS", None
            continue
        if host_counters:
            failures = {host_failure(r.get("host_delta")) for r in all_rows} - {None}
            if failures:
                yield case, "+".join(sorted(failures)), None
                continue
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


def delivery_screen(verdicts):
    """Require the raw control and delivery to survive every paired trial."""
    failures = {}
    for case, status, pairs in verdicts:
        reasons = []
        if pairs is None:
            reasons.append(status)
        else:
            _, _, slowest, _, growth = delivery_metrics(pairs)
            if slowest < 10:
                reasons.append("speed")
            if growth > 1.05:
                reasons.append("bytes")
            # Comparing the two suite peaks can hide a spike in a different trial.
            if any(b["max_rss_kib"] > 1.05 * a["max_rss_kib"] for a, b in zip(*pairs, strict=True)):
                reasons.append("rss")
        failures[case] = reasons

    for case, reasons in failures.items():
        scene, codec, *window = case
        if codec == "raw":
            continue
        control = failures.get((scene, "raw", *window), ["INCOMPLETE"])
        yield case, [f"raw:{r}" for r in control] + [f"{codec}:{r}" for r in reasons]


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
    parser.add_argument("--screen-10x", action="store_true",
                        help="check every raw and compressed process pair for speed, size and RSS")
    parser.add_argument("--mac-counters", action="store_true",
                        help="require Darwin process counters for every export")
    parser.add_argument("--host-counters", action="store_true",
                        help="require host counters even for receipts without any samples of them")
    add_suite_args(parser)
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("expected at least one measurement")
    if args.screen_10x and (not args.delivery or args.codecs_only or args.repeat < 3):
        parser.error("--screen-10x requires a delivery suite with raw controls and at least three pairs")
    cases = selected_cases(args)
    rows = [json.loads(line) for line in args.receipts.read_text().splitlines()]
    verdicts = list(summarize(rows, cases, args.baseline, args.candidate, args.repeat,
                              host_counters=args.host_counters, mac_counters=args.mac_counters))
    columns = "base_ms head_ms paired_speedup base_peak_MiB head_peak_MiB process_ratio rss_ratio"
    if args.delivery:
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
        if args.delivery:
            metrics.extend(delivery_metrics(pairs))
        print(*case, status, *(f"{number:.3f}" for number in metrics))
    if args.screen_10x:
        for case, reasons in delivery_screen(verdicts):
            print("10x", *case, "KILLED" if reasons else "RETEST", *reasons)
    summary = aggregate(verdicts)
    if not summary:
        print("Aggregate withheld due to incomplete samples, changed output or host counter failures")
        return 1
    print("cases", len(cases), "repeats", args.repeat, "screen" if args.repeat < 5 else "paired")
    for metric, (mean, worst, ratio) in summary.items():
        print(metric, "geomean", f"{mean:.4f}", "worst", *worst, f"{ratio:.4f}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
