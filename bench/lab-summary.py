"""Summarize verified ABBA runs from one results.txt per lab job."""

import argparse
import math
from pathlib import Path
from statistics import geometric_mean

RATES = (20000, 22, 32)
SCENES = {"title", "hold", "cards", "demo", "moving", "dense", "ramp10"}


def read_runs(files):
    runs = {}
    for path in files:
        for line in path.read_text().splitlines():
            if not line.startswith("HINT "):
                continue
            _, scene, rate, *samples = line.split()
            key = (int(rate), scene)
            times = list(map(float, samples))
            if key in runs or key[0] not in RATES or len(times) != 4:
                raise SystemExit(f"Unexpected or duplicate result {line}")
            if not all(math.isfinite(t) and t > 0 for t in times):
                raise SystemExit(f"Bad timing {line}")
            a, b, c, d = times
            runs[key] = ((a + d) / 2, (b + c) / 2)
    return runs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", type=Path, nargs="+")
    runs = read_runs(parser.parse_args().files)
    scenes = SCENES | {scene for _, scene in runs}
    missing = [(r, s) for r in RATES for s in sorted(scenes) if (r, s) not in runs]
    if missing:
        raise SystemExit(f"Missing verified pairs {missing}")
    print("Encoder time only. Each input counts once per rate. Hold is a title subset.")
    failed = False
    for r in RATES:
        print(f"\nRate {r}   scene        base ms    rest ms    speed   time change")
        speed = {}
        for scene in sorted(scenes):
            base, rest = runs[r, scene]
            ratio = base / rest
            speed[scene] = ratio
            target = 2 if scene in {"title", "hold"} else 1 / 1.02
            flag = " HOLD" if ratio < target else ""
            failed |= bool(flag)
            print(f"{scene:18} {base:10.3f} {rest:10.3f} {ratio:7.3f}x {rest / base - 1:+9.2%}{flag}")
        worst = min(speed, key=speed.get)
        regression = max(0, 1 / speed[worst] - 1)
        print(f"Geomean {geometric_mean(speed.values()):.3f}x   worst {worst}   max regression {regression:.2%}")
    print("Partial corpus only. No whole-export, alpha or metadata verdict.")
    if failed:
        raise SystemExit("Hold for performance review")


if __name__ == "__main__":
    main()
