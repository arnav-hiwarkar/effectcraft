"""Cold CPU movie screen on Linux. Keep the OS scheduler as the control."""
import argparse
import json
from pathlib import Path

from compare import aggregate, paired_ratios, summarize
from run import SCENES, digest, measure

# Long enough to exercise overlapping batches, including render-bound controls.
CASES = [(scene, "h264", 1280, 720, 60) for scene in (*SCENES, "footage")]
CASES += [("moving", codec, 640, 360, 48) for codec in ("hevc", "main10", "av1")]
CASES += [("cards", "h264", 3840, 2160, 36)]
REPEAT = 5


def verified(row, requested):
    counts = [row.get(key) for key in ("feed_attempts", "feed_applied", "feed_restored")]
    return (row.get("feed_requested") is requested and all(type(n) is int for n in counts)
            and counts[0] == counts[1] == counts[2]
            and (counts[0] > 0 if requested else counts[0] == 0))


def screen(rows, cases=CASES):
    trials = list(summarize(rows, cases, "os", "fast", REPEAT, same_binary=True))
    scores = aggregate(trials)
    if not scores:
        return dict(status="withhold", issues=[(case, status) for case, status, pair in trials if not pair])
    for case, _, pair in trials:
        for requested, group in zip((False, True), pair, strict=True):
            if any(not verified(r, requested) for r in group):
                return dict(status="withhold", unverified=case)
    # A fast screen still needs a scheduler trace for starvation and residency.
    mean, _, ratio = scores["process_s"]
    return dict(status="kill" if mean < 1.05 or ratio < 1 / 1.10 else "trace required",
                scores=scores, cases=[(case, status, paired_ratios(pair)) for case, status, pair in trials])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("results", type=Path)
    parser.add_argument("--threads", type=int, required=True)
    args = parser.parse_args()
    if args.threads < 2:
        parser.error("need overlapping movie pools")
    exe = args.binary.resolve(strict=True)
    sha = digest(exe)
    rows = []
    with args.results.open("x") as receipts:
        for index, case in enumerate(CASES):
            for rep in range(REPEAT):
                for arm in ("os", "fast")[::(-1 if (index + rep) % 2 else 1)]:
                    if digest(exe) != sha:
                        raise ValueError("binary changed during screen")
                    row = dict(case=case, rep=rep, binary=arm, sha256=sha, threads=args.threads)
                    row.update(measure(exe, case, args.results.parent, args.threads, fast_feed=arm == "fast"))
                    print(json.dumps(row), file=receipts, flush=True)
                    rows.append(row)
                    if not verified(row, arm == "fast"):
                        raise SystemExit(f"withhold: placement unverified for {case}, {arm}")
    result = screen(rows)
    print(json.dumps(result, indent=2))
    return int(result["status"] != "trace required")


if __name__ == "__main__":
    raise SystemExit(main())
