"""H105 single-frame mezzanine experiment. Never writes EffectCraft cache entries.

Run with SvtJpegxsEncApp and SvtJpegxsDecApp on PATH, NumPy and python-lz4.
JSON lines separate measured helper costs from modelled render budgets.
"""
import argparse
import json
import math
from pathlib import Path
from statistics import median
import subprocess
import tempfile
from time import perf_counter_ns

import lz4.block
import numpy as np


def crossover(pairs, render_ms, hits):
    """One fill shared by hits. The original render and full delivery cancel."""
    spent = median(write + hits * read for write, read in pairs)
    saved = hits * render_ms
    # A sufficient threshold for every sampled pair, including the slowest.
    thresholds = [math.floor(write / (render_ms - read)) + 1
                  for write, read in pairs if read < render_ms]
    return dict(hits=hits, render_ms=render_ms, net_ms=saved - spent,
                kill=spent >= saved,
                hits_to_win_all_samples=max(thresholds) if len(thresholds) == len(pairs) else None)


def scenes(w, h):
    # Original procedural stress inputs, generated in memory in premultiplied RGBA.
    x = np.arange(w, dtype=np.uint32)[None, :]
    y = np.arange(h, dtype=np.uint32)[:, None]
    frame = np.empty((h, w, 4), dtype=np.uint8)
    frame[:] = (21, 42, 83, 255)
    yield "solid", frame.copy()
    frame[(x % 43 < 2) | (y % 29 < 1)] = (255, 225, 120, 255)
    yield "thin-grid", frame.copy()
    frame[..., 0] = x * 255 // (w - 1)
    frame[..., 1] = y * 255 // (h - 1)
    frame[..., 2] = (x + y) * 255 // (w + h - 2)
    yield "ramp", frame.copy()
    rng = np.random.default_rng(105)
    frame[..., :3] = rng.integers(256, size=(h, w, 3), dtype=np.uint8)
    yield "noise", frame.copy()
    frame[..., 3] = x * 255 // (w - 1)
    frame[..., :3] = frame[..., :3].astype(np.uint16) * frame[..., 3:] // 255
    yield "alpha-noise", frame


def run_helper(*args):
    result = subprocess.run(args, capture_output=True, timeout=120)
    if result.returncode:
        raise RuntimeError(f"{args[0]} failed: {result.stderr[-1000:]!r}")


def roundtrip(frame, mode, folder):
    h, w, _ = frame.shape
    src, stream, dst = (folder / name for name in ("rgb", "frame.jxs", "decoded"))
    flags = ["--lossless", "1", "--coding-raw", "0"] if mode == "lossless" else ["--bpp", "3"]
    start = perf_counter_ns()
    src.write_bytes(frame[..., :3].transpose(2, 0, 1).tobytes())
    alpha = lz4.block.compress(frame[..., 3].tobytes())
    run_helper("SvtJpegxsEncApp", "-i", src, "-b", stream, "-w", str(w), "-h", str(h),
               "--input-depth", "8", "--colour-format", "rgb", "--lp", "1", *flags)
    size = stream.stat().st_size
    if not size:
        raise ValueError("empty JPEG XS stream")
    written = perf_counter_ns()
    run_helper("SvtJpegxsDecApp", "-i", stream, "-o", dst, "--lp", "1")
    decoded = np.empty_like(frame)
    decoded[..., :3] = np.fromfile(dst, dtype=np.uint8).reshape(3, h, w).transpose(1, 2, 0)
    decoded[..., 3] = np.frombuffer(lz4.block.decompress(alpha), dtype=np.uint8).reshape(h, w)
    end = perf_counter_ns()
    return decoded, size + len(alpha), (written - start) / 1e6, (end - written) / 1e6


def measure(frame, mode, repeats):
    raw = frame.tobytes()
    proxy = []
    writes, reads, totals, sizes = [], [], [], []
    peak = 0
    for _ in range(repeats):
        start = perf_counter_ns()
        payload = lz4.block.compress(raw)
        restored = lz4.block.decompress(payload)
        proxy.append((perf_counter_ns() - start) / 1e6)
        if restored != raw:
            raise ValueError("LZ4 proxy did not roundtrip")
        budget = len(payload)
        del payload, restored
        # Fresh paths prevent a failed helper from reusing an earlier output.
        with tempfile.TemporaryDirectory() as directory:
            decoded, size, write, read = roundtrip(frame, mode, Path(directory))
        if not np.array_equal(frame[..., 3], decoded[..., 3]):
            raise ValueError("alpha changed")
        peak = max(peak, int(np.abs(decoded.astype(np.int16) - frame).max()))
        writes.append(write)
        reads.append(read)
        totals.append(write + read)
        sizes.append(size)
    return dict(measured=dict(write_ms=writes, read_ms=reads, median_pair_ms=median(totals),
                              lz4_proxy_pair_ms=proxy,
                              max_error=peak, payload_bytes=sizes, lz4_proxy_bytes=budget),
                exact_veto=peak != 0, size_kill=max(sizes) > budget,
                proxy_kill=median(totals) >= median(proxy),
                free_fill_10x_ruled_out=median(reads) > 16.67 / 10,
                time_kill=median(totals) >= 16.67,
                modelled=[crossover(list(zip(writes, reads)), render, hits)
                          for render in (1, 16.67, 100) for hits in (0, 1, 2, 10)])


def inputs(args):
    if args.rgba:
        width, height, path = args.rgba
        w, h = int(width), int(height)
        if min(w, h) <= 0 or Path(path).stat().st_size != w * h * 4:
            raise ValueError("expected one tightly packed RGBA8 frame")
        yield "external", np.fromfile(path, dtype=np.uint8).reshape(h, w, 4)
        return
    yield from scenes(640, 360)
    yield from scenes(1920, 1080)
    if args.uhd:
        yield from scenes(3840, 2160)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repeats", type=int, default=3)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--uhd", action="store_true")
    source.add_argument("--rgba", nargs=3, metavar=("WIDTH", "HEIGHT", "FILE"),
                        help="one premultiplied RGBA8 frame instead of procedural scenes")
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("need at least one repeat")
    for name, frame in inputs(args):
        h, w, _ = frame.shape
        for mode in ("3bpp", "lossless"):
            row = dict(scene=name, width=w, height=h, mode=mode, regime="iterative",
                       unmeasured=["cuts-only", "HW", "PNG", "cold export"])
            print(json.dumps({**row, **measure(frame, mode, args.repeats)}), flush=True)


if __name__ == "__main__":
    main()
