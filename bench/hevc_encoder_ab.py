"""Compare builds of the software HEVC encoder on the same raw pictures, at matched quality.

Encoder only. It times no render, conversion, mux or process start, so none of its ratios is an
export speedup. See hevc_encoder_ab.md.
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
from statistics import median
import subprocess
import tempfile

CLOCK = 100  # /proc/self/stat ticks per second on Linux.


def parse_clip(text):
    """`moving-960x540.yuv` holds bytes, `moving10-960x540.p10` little-endian 10-bit words."""
    path = Path(text)
    name, _, size = path.stem.rpartition("-")
    width, _, height = size.partition("x")
    if not name or path.suffix not in (".yuv", ".p10"):
        raise ValueError(f"{path.name}: expected NAME-WxH.yuv or .p10")
    return dict(path=path, name=name, w=int(width), h=int(height), bits=10 if path.suffix == ".p10" else 8)


def plane_psnr(clip, frames, recon):
    import numpy as np

    kind, peak = ("<u2", 1023) if clip["bits"] == 10 else ("u1", 255)
    luma = clip["w"] * clip["h"]
    source = np.memmap(clip["path"], kind, "r", shape=(frames, luma * 3 // 2))
    coded = np.memmap(recon, kind, "r")
    if coded.size != source.size:
        raise ValueError("wrong number of pictures")
    sse = np.zeros(3)
    for a, b in zip(source, coded.reshape(source.shape)):
        diff = (a.astype(np.int64) - b) ** 2
        sse += [part.sum() for part in np.split(diff, [luma, luma * 5 // 4])]
    counts = np.array([luma, luma // 4, luma // 4]) * frames
    # A plane without error has no finite PSNR: leave it out of the curves.
    return [10 * math.log10(peak**2 * n / e) if e else None for n, e in zip(counts, sse)]


def encode(exe, clip, frames, qp, root, check=False):
    stream, recon = root / "out.h265", root / "recon.yuv"
    command = [exe, clip["path"], *(str(v) for v in (clip["w"], clip["h"], frames, clip["bits"], qp)), stream]
    line = subprocess.run(command + [recon] * check, check=True, capture_output=True, text=True, timeout=900).stdout
    wall, ticks, size = line.split()
    row = dict(wall_s=float(wall), cpu_s=int(ticks) / CLOCK, bytes=int(size), sha256=hashlib.sha256(stream.read_bytes()).hexdigest())
    if check:
        # The reconstruction is the encoder's own claim: an independent decoder has to agree.
        pix = "yuv420p10le" if clip["bits"] == 10 else "yuv420p"
        decoded = root / "decoded.yuv"
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-y", "-threads", "1", "-i", stream, "-fps_mode", "passthrough",
                        "-pix_fmt", pix, "-f", "rawvideo", decoded], check=True, timeout=900)
        if hashlib.file_digest(decoded.open("rb"), "md5").digest() != hashlib.file_digest(recon.open("rb"), "md5").digest():
            raise ValueError(f"{clip['name']} QP {qp}: decoder and encoder disagree")
        row["psnr"] = plane_psnr(clip, frames, decoded)
    return row


def bd_rate(base, test):
    """Mean rate change in percent at equal quality, or None. Points are (bytes, dB)."""
    from scipy.interpolate import PchipInterpolator

    curves = []
    for points in (base, test):
        points = sorted(points, key=lambda p: p[0])
        if len(points) < 4 or any(q is None for _, q in points) or any(b[1] <= a[1] for a, b in zip(points, points[1:])):
            return None
        curves.append(PchipInterpolator([q for _, q in points], [math.log(r) for r, _ in points]))
    low = max(c.x[0] for c in curves)
    high = min(c.x[-1] for c in curves)
    if high <= low:
        return None
    a, b = (c.integrate(low, high) / (high - low) for c in curves)
    return 100 * (math.exp(b - a) - 1)


def summarize(rows, base, test):
    """One line per clip, then the totals. A clip that is missing a point raises."""
    cells = {}
    for row in rows:
        cells.setdefault(row["clip"], {}).setdefault(row["qp"], {}).setdefault(row["arm"], []).append(row)
    clips = []
    for clip, qps in cells.items():
        cpu, wall, same, curves = [], [], 0, {base: [], test: []}
        for qp, arms in sorted(qps.items()):
            pairs = list(zip(sorted(arms[base], key=lambda r: r["rep"]), sorted(arms[test], key=lambda r: r["rep"]), strict=True))
            cpu.append(median(a["cpu_s"] / b["cpu_s"] for a, b in pairs))
            wall.append(median(a["wall_s"] / b["wall_s"] for a, b in pairs))
            same += arms[base][0]["sha256"] == arms[test][0]["sha256"]
            for arm in (base, test):
                if len({r["sha256"] for r in arms[arm]}) != 1:
                    raise ValueError(f"{clip} QP {qp}: {arm} is not deterministic")
                first = next(r for r in arms[arm] if "psnr" in r)
                curves[arm].append((first["bytes"], first["psnr"]))
        bd = [bd_rate(*([(r, q[plane]) for r, q in curves[arm]] for arm in (base, test))) for plane in range(3)]
        clips.append(dict(clip=clip, cpu=geomean(cpu), worst_cpu=min(cpu), wall=geomean(wall), bd=bd, same=same, cells=len(qps)))
    return clips


def geomean(values):
    values = list(values)
    return math.exp(sum(map(math.log, values)) / len(values))


def report(clips, base, test):
    def percent(v):
        return "     n/a" if v is None else f"{v:+7.2f}%"

    print(f"{base} / {test}, encoder only\n{'clip':28}{'cpu':>7}{'worst':>7}{'wall':>7}   BD-rate Y / Cb / Cr")
    for c in clips:
        print(f"{c['clip']:28}{c['cpu']:7.3f}{c['worst_cpu']:7.3f}{c['wall']:7.3f}  " + " ".join(map(percent, c["bd"])))
    means = [[c["bd"][p] for c in clips if c["bd"][p] is not None] for p in range(3)]
    print(f"{'geometric mean':28}{geomean(c['cpu'] for c in clips):7.3f}{min(c['worst_cpu'] for c in clips):7.3f}"
          f"{geomean(c['wall'] for c in clips):7.3f}  " + " ".join(percent(sum(m) / len(m) if m else None) for m in means))
    same, cells = (sum(c[k] for c in clips) for k in ("same", "cells"))
    print(f"same bytes in {same} of {cells} cells" + ("; unless the change is meant to be exact, check the builds" if same == cells else ""))
    print("BD-rate means cover", " / ".join(f"{len(m)} of {len(clips)}" for m in means), "clips")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    parser.add_argument("--arm", action="append", required=True, metavar="NAME=EXE", help="twice or more; the first is the baseline")
    parser.add_argument("--clips", nargs="+", type=parse_clip, default=[])
    parser.add_argument("--frames", type=int, default=12)
    parser.add_argument("--qp", nargs="+", type=int, default=[18, 24, 30, 36])
    parser.add_argument("--repeat", type=int, default=3)
    args = parser.parse_args()
    arms = dict(a.split("=", 1) for a in args.arm)
    builds = {arm: hashlib.sha256(Path(exe).read_bytes()).hexdigest() for arm, exe in arms.items()}
    # An interrupted run continues where it stopped, but never with another build.
    old = [json.loads(line) for line in args.results.read_text().splitlines()] if args.results.exists() else []
    if any(row["build"] != builds.get(row["arm"], row["build"]) or row["frames"] != args.frames for row in old):
        parser.error("the results are of other builds or another length")
    done = {(row["clip"], row["qp"], row["arm"], row["rep"]) for row in old}
    if args.clips:
        with args.results.open("a") as out, tempfile.TemporaryDirectory(dir=args.results.parent) as tmp:
            for clip in args.clips:
                for qp in args.qp:
                    for rep in range(args.repeat):
                        for arm in list(arms)[:: -1 if rep % 2 else 1]:
                            if (clip["name"], qp, arm, rep) in done:
                                continue
                            row = dict(clip=clip["name"], qp=qp, arm=arm, rep=rep, frames=args.frames, build=builds[arm])
                            row.update(encode(arms[arm], clip, args.frames, qp, Path(tmp), check=rep == 0))
                            print(json.dumps(row), file=out, flush=True)
    rows = [json.loads(line) for line in args.results.read_text().splitlines()]
    base, *others = arms
    for test in others:
        report(summarize(rows, base, test), base, test)


if __name__ == "__main__":
    main()
