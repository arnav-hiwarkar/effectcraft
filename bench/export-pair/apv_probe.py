"""H99 CPU iterative cache probe. Synthetic inputs generated here, no assets."""
import argparse
import json
import math
import statistics
import time

import numpy as np

from apv_cache import decode, encode, pack_alpha, unpack_alpha


def scenes(w, h, count):
    t, y, x = np.ogrid[:count, :h, :w]
    rng = np.random.default_rng(99)
    ramp = (x * 1023 // (w - 1) + t * 3 + y) % 1024
    edge = ((x - t * 9) % 79 < 39) ^ (y % 53 < 26)
    noise = rng.integers(0, 1024, ramp.shape)
    for name, luma, alpha in (
        ("gradient", ramp, ramp),
        ("cards", edge * 1023, edge * 1023),
        ("grain", (ramp * 7 + noise) // 8, np.zeros_like(ramp)),
        ("noise", noise, rng.integers(0, 1024, ramp.shape)),
    ):
        color = np.stack([64 + luma * 876 // 1023, 512 + (ramp - 512) // 2,
                          512 + (luma - 512) // 3], axis=1).astype("<u2")
        yield name, color, alpha.astype("<u2")


def measure(ffmpeg, color, alpha, qp):
    n, _, h, w = color.shape
    raw = color.tobytes()
    planes = [p.tobytes() for p in alpha]
    start = time.perf_counter()
    movie = encode(ffmpeg, w, h, raw, qp)
    records = [pack_alpha(p) for p in planes]
    middle = time.perf_counter()
    decoded = decode(ffmpeg, movie, len(raw))
    restored = [unpack_alpha(r, 2 * w * h) for r in records]
    end = time.perf_counter()
    if restored != planes:
        raise ValueError("kill: alpha mismatch")
    diff = color.astype(np.float64) - np.frombuffer(decoded, "<u2").reshape(color.shape)
    mse = float(np.mean(diff * diff))
    return dict(qp=qp, bytes=len(movie) + sum(map(len, records)), mse=mse,
                psnr=10 * math.log10(1023**2 / mse) if mse else "exact",
                write=middle - start, read=end - middle, total=end - start)


def verdict(base, points):
    matched = [p for p in points if p["bytes"] <= 1.05 * base["bytes"] and p["mse"] <= base["mse"]]
    if not matched:
        return dict(status="unmatched")
    best = min(matched, key=lambda p: p["total"])
    # Independent medians model a write reused across ten full reads.
    reuse = (base["write"] + 10 * base["read"]) / (best["write"] + 10 * best["read"])
    return dict(modelled_speed_ten_reads=reuse, status="slower" if best["total"] > base["total"] else "candidate",
                qp=best["qp"], speed=base["total"] / best["total"],
                write_speed=base["write"] / best["write"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ffmpeg")
    parser.add_argument("--size", type=int, nargs=2, default=[320, 180])
    parser.add_argument("--scene", choices=("gradient", "cards", "grain", "noise"))
    parser.add_argument("--frames", type=int, default=4)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--qp", type=int, nargs="+", default=[12, 18, 24, 30, 36])
    args = parser.parse_args()
    if min(args.size) < 16 or min(args.frames, args.repeat) < 1:
        parser.error("need dimensions >=16 and positive frames and repeats")
    print(json.dumps(vars(args)), flush=True)
    for name, color, alpha in scenes(*args.size, args.frames):
        if args.scene and name != args.scene:
            continue
        # Probe native auxiliary alpha separately, before using the exact sidecar.
        raw = np.concatenate([color, alpha[:, None]], axis=1)
        movie = encode(args.ffmpeg, *args.size, raw.tobytes(), 24, native=True)
        result = decode(args.ffmpeg, movie, raw.nbytes, native=True)
        errors = np.frombuffer(result, "<u2").reshape(raw.shape)[:, 3] != alpha
        print(json.dumps(dict(scene=name, native_qp24_alpha_errors=int(errors.sum()),
                              samples=alpha.size)), flush=True)
        samples = {qp: [] for qp in [None, *args.qp]}
        for i in range(args.repeat):
            for qp in (reversed(samples) if i % 2 else samples):
                samples[qp].append(measure(args.ffmpeg, color, alpha, qp))
        rows = []
        for trials in samples.values():
            row = trials[0].copy()
            for key in ("write", "read", "total"):
                row[key] = statistics.median(t[key] for t in trials)
            rows.append(row)
        print(json.dumps(dict(scene=name, points=rows, **verdict(rows[0], rows[1:])),
                         allow_nan=False), flush=True)


if __name__ == "__main__":
    main()
