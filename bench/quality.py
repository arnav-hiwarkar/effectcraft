# Compare each experimental arm with the full-search baseline, across all pictures.
import math
import statistics
import sys
from decimal import Decimal

c, scene, count, *rates = sys.argv[1:]
count = int(count)
failed = False


def load(rate, mode):
    path = f"{c}-{rate}-{mode}.psnr"
    with open(path) as file:
        rows = [[Decimal(v) for v in line.split()] for line in file]
    if len(rows) != count or count <= 0:
        raise ValueError(f"{path} has {len(rows)} pictures, expected {count}")
    if any(len(p) != 4 or not all(map(math.isfinite, p)) or p[3] <= 0 or p[3] != int(p[3]) for p in rows):
        raise ValueError(f"Invalid PSNR or packet size in {path}")
    return rows


def timings():
    samples = {mode: [] for mode in ("0", "N", "M")}
    with open(f"{c}-times.txt") as file:
        for line in file:
            tag, codec, rate, arm, ms, unit, size, byte_unit, frames, pictures = line.split()
            if (tag, codec, rate, unit, byte_unit, frames, pictures) != (
                "TIME", c, "20000", "ms,", "bytes,", str(count), "pictures"
            ) or int(ms) <= 0 or int(size) <= 0:
                raise ValueError(f"Invalid timing row {line!r}")
            if arm not in ("[0]", "[N]", "[M]"):
                raise ValueError(f"Unknown lab arm {arm!r}")
            samples[arm[1]].append(int(ms))
    if any(len(values) != 5 for values in samples.values()):
        raise ValueError(f"Incomplete timing samples for {c}")
    return {mode: statistics.median(values) for mode, values in samples.items()}


elapsed = timings()
mean = statistics.mean
for l in ["N", "M"]:
    print(f"MEDIAN {c} [{l}] {elapsed['0']} -> {elapsed[l]} ms")
    if scene == "moving" and 100 * elapsed[l] > 101 * elapsed["0"]:
        print(f"REJECT {c} [{l}] moving median elapsed increased by more than 1%")
        failed = True
    pts = {"0": [], l: []}
    for r in rates:
        a, b = load(r, "0"), load(r, l)
        size = [sum(p[3] for p in x) for x in (a, b)]
        d = [[q[i] - p[i] for p, q in zip(a, b, strict=True)] for i in range(3)]
        w = min(range(len(a)), key=lambda t: d[0][t])
        print(f"QUALITY {c} {r} [{l}] size {100*(size[1]/size[0]-1):+.2f}% ({size[0]:.0f}) PSNR Y {mean([p[0] for p in a]):.2f} "
              f"mean {mean(d[0]):+.3f} U {mean(d[1]):+.3f} V {mean(d[2]):+.3f} worst picture Y {d[0][w]:+.3f} (picture {w}) U {min(d[1]):+.3f} V {min(d[2]):+.3f}")
        reasons = []
        if 100 * size[1] > 101 * size[0]:
            reasons.append("size")
        for plane, delta in zip("YUV", d):
            if mean(delta) < Decimal("-0.05"):
                reasons.append(f"{plane} mean")
            if min(delta) < Decimal("-0.2"):
                reasons.append(f"{plane} picture {delta.index(min(delta))}")
        if reasons:
            print(f"REJECT {c} {r} [{l}] {', '.join(reasons)}")
            failed = True
        if int(r) <= 255:
            for k, x, s in (("0", a, size[0]), (l, b, size[1])):
                pts[k].append((float(mean([p[0] for p in x])), math.log(s)))
    p, q = sorted(pts["0"]), sorted(pts[l])
    lo, hi = max(p[0][0], q[0][0]), min(p[-1][0], q[-1][0])

    def at(v, x):
        for (x0, y0), (x1, y1) in zip(v, v[1:]):
            if x <= x1:
                return y0 + (y1 - y0) * (x - x0) / max(x1 - x0, 1e-9)
        return v[-1][1]

    if hi > lo:
        xs = [lo + (hi - lo) * i / 200 for i in range(201)]
        print(f"BD-RATE {c} [{l}] {100*(math.exp(mean([at(q, x) - at(p, x) for x in xs]))-1):+.2f}% over {lo:.1f}-{hi:.1f} dB (straight lines between 4 points)")

sys.exit(int(failed))
