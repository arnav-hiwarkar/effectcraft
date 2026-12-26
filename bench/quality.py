# quality.py CODEC RATE...: size and PSNR of each picture (CODEC-RATE-LAB.psnr) against LAB=0
import sys, math
c, rates = sys.argv[1], sys.argv[2:]
def load(r, l): return [[float(v) for v in line.split()] for line in open(f'{c}-{r}-{l}.psnr')]
mean = lambda v: sum(v) / len(v)
for l in ['', 'M']:
    pts = {'0': [], l: []}
    for r in rates:
        a, b = load(r, '0'), load(r, l)
        size = [sum(p[3] for p in x) for x in (a, b)]
        d = [[q[i] - p[i] for p, q in zip(a, b)] for i in range(3)]
        w = min(range(len(a)), key=lambda t: d[0][t])
        print(f"QUALITY {c} {r} [{l}] size {100*(size[1]/size[0]-1):+.2f}% ({size[0]:.0f}) PSNR Y {mean([p[0] for p in a]):.2f} "
              f"mean {mean(d[0]):+.3f} U {mean(d[1]):+.3f} V {mean(d[2]):+.3f} worst picture Y {d[0][w]:+.3f} (picture {w}) U {min(d[1]):+.3f} V {min(d[2]):+.3f}")
        if int(r) <= 255:
            for k, x, s in (('0', a, size[0]), (l, b, size[1])): pts[k].append((mean([p[0] for p in x]), math.log(s)))
    p, q = sorted(pts['0']), sorted(pts[l])
    lo, hi = max(p[0][0], q[0][0]), min(p[-1][0], q[-1][0])
    def at(v, x):
        for (x0, y0), (x1, y1) in zip(v, v[1:]):
            if x <= x1: return y0 + (y1 - y0) * (x - x0) / max(x1 - x0, 1e-9)
        return v[-1][1]
    if hi > lo:
        xs = [lo + (hi - lo) * i / 200 for i in range(201)]
        print(f"BD-RATE {c} [{l}] {100*(math.exp(mean([at(q, x) - at(p, x) for x in xs]))-1):+.2f}% over {lo:.1f}-{hi:.1f} dB (straight lines between 4 points)")
