"""H103. Isolated RGBA8 payload experiment, never touches the application cache."""
import argparse
import json
import statistics
import tempfile
import time
from pathlib import Path

import lz4.block
import numpy as np


def scenes(w, h):
    # Original procedural premultiplied frames. Alpha includes non-binary edges.
    y, x = np.ogrid[:h, :w]
    pixels = np.zeros((h, w, 4), dtype=np.uint8)
    yield "sparse", pixels.tobytes()
    pixels[h//4:3*h//4, w//4:3*w//4] = (127, 69, 0, 127)
    yield "card", pixels.tobytes()
    pixels[:, :, 3] = 255
    pixels[:, :, 0] = x * 255 // w
    pixels[:, :, 1] = y * 255 // h
    yield "gradient", pixels.tobytes()
    pixels[:, :, 2] = ((x // 7 + y // 9) % 2) * 255
    yield "grid", pixels.tobytes()
    pixels[:, :, :] = ((x + 3*y) % 256)[:, :, None]
    yield "alpha", pixels.tobytes()
    rng = np.random.default_rng(103)
    pixels[:, :, :3] = rng.integers(256, size=(h, w, 3), dtype=np.uint8)
    pixels[:, :, 3] = 255
    yield "grain", pixels.tobytes()


def timed(fn):
    start = time.perf_counter_ns()
    value = fn()
    return time.perf_counter_ns() - start, value


def model(raw, packed, decode_ns, storage=6, upload=20, gpu=14):
    # Decimal GB/s == bytes/ns. Serial stages, equal packed sizes, zero setup.
    io = packed / storage
    baseline = io + decode_ns + raw / upload
    budget = baseline / 2 - io
    return {"model_load_ratio": baseline / (io + raw / gpu),
            "model_required_gpu_GBs": raw / budget if budget > 0 else None}


def cpu_probe(frame, path, repeats):
    packed = lz4.block.compress(frame, store_size=True)
    path.write_bytes(packed)
    decode, load = [], []
    for _ in range(repeats):
        elapsed, data = timed(lambda: lz4.block.decompress(packed))
        if data != frame:
            raise ValueError("LZ4 decode mismatch")
        decode.append(elapsed)
        elapsed, data = timed(lambda: lz4.block.decompress(path.read_bytes()))
        if data != frame:
            raise ValueError("LZ4 reload mismatch")
        load.append(elapsed)
    median = statistics.median(decode)
    return {"lz4_bytes": len(packed), "decode_ns": decode, "warm_load_ns": load,
            **model(len(frame), len(packed), median)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="scratch on target storage")
    parser.add_argument("--pairs", type=int, default=7)
    args = parser.parse_args()
    if args.pairs < 5:
        parser.error("use at least five pairs")
    with tempfile.TemporaryDirectory(dir=args.directory) as root:
        path = Path(root) / "frame.lz4"
        for w, h in [(321, 181), (1920, 1080), (3840, 2160)]:
            for name, frame in scenes(w, h):
                row = {"scene": name, "width": w, "height": h, "raw_bytes": len(frame),
                       **cpu_probe(frame, path, args.pairs)}
                print(json.dumps(row, allow_nan=False), flush=True)


if __name__ == "__main__":
    main()
