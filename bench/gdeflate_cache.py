"""H103. Isolated RGBA8 payload experiment, never touches the application cache."""
import argparse
import json
import statistics
import tempfile
import time
from pathlib import Path


def scenes(w, h):
    import numpy as np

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
    import lz4.block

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


def summarize(pairs, extra_write_ns):
    ratios = [cpu / gpu for cpu, gpu in pairs]
    saved = statistics.median(cpu - gpu for cpu, gpu in pairs)
    orders = [statistics.median(ratios[i::2]) for i in range(2)]
    return {"paired_median": statistics.median(ratios), "order_medians": orders,
            "hits_to_profit": max(1, extra_write_ns // saved + 1) if saved > 0 else None,
            "verdict": "kill-load" if min(orders) < 2 or statistics.median(ratios) < 2
                       else "hold-render-unmeasured"}


def paired_loads(frame, loaders, reset, readback, repeats):
    # Poison the shared destination before each arm so a no-op cannot pass.
    pairs = []
    for index in range(-1, repeats):
        sample = [0, 0]
        for arm in ((0, 1) if index % 2 == 0 else (1, 0)):
            reset()
            sample[arm], _ = timed(loaders[arm])
            if readback() != frame:
                raise ValueError(f"arm {arm} did not restore the exact RGBA bytes")
        if index >= 0:
            pairs.append(sample)
    return pairs


def hardware_probe(frame, path, repeats):
    import os
    # Set before KvikIO initialises. Driver-level routing still needs tracing.
    os.environ["KVIKIO_COMPAT_MODE"] = "OFF"
    os.environ["KVIKIO_GDS_THRESHOLD"] = "0"
    import lz4.block
    import numpy as np
    import cupy as cp
    import kvikio
    from nvidia import nvcomp

    sync = cp.cuda.runtime.deviceSynchronize
    codec = nvcomp.Codec(algorithm="GDeflate")
    target = cp.asarray(np.frombuffer(frame, dtype=np.uint8))
    compressed = path.with_suffix(".gdeflate")
    sync()

    def write_gpu():
        encoded = codec.encode(nvcomp.as_array(target))
        sync()
        payload = bytes(encoded.cpu())
        # Include actual storage padding in all loads, never pass it to nvCOMP.
        compressed.write_bytes(payload + bytes(-len(payload) % 4096))
        return len(payload)

    def write_cpu():
        path.write_bytes(lz4.block.compress(frame, store_size=True))

    write_gpu()
    gpu_write, length = timed(write_gpu)
    cpu_write, _ = timed(write_cpu)
    size = compressed.stat().st_size
    buf = cp.empty(size + 4095, dtype=cp.uint8)
    start = -buf.data.ptr % 4096
    staging = buf[start:start + size]

    def cpu_load():
        data = lz4.block.decompress(path.read_bytes())
        target.set(np.frombuffer(data, dtype=np.uint8))
        sync()

    def gpu_load():
        with kvikio.CuFile(str(compressed), "r") as handle:
            if handle.read(staging) != size:
                raise IOError("incomplete GDeflate read")
        codec.decode(nvcomp.as_array(staging[:length]), out=target)
        sync()

    def reset():
        target.fill(0xA5)
        staging.fill(0)
        sync()

    pairs = paired_loads(frame, (cpu_load, gpu_load), reset,
                         lambda: target.get().tobytes(), repeats)
    return {"gdeflate_bytes": length, "disk_bytes": size, "staging_alloc_bytes": buf.nbytes,
            "cpu_write_ns": cpu_write, "gpu_write_ns": gpu_write, "cpu_gpu_ns": pairs,
            **summarize(pairs, gpu_write - cpu_write)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="scratch on target storage")
    parser.add_argument("--pairs", type=int, default=7)
    parser.add_argument("--gpu", action="store_true", help="require nvCOMP, CuPy and KvikIO")
    args = parser.parse_args()
    if args.pairs < 5:
        parser.error("use at least five pairs")
    with tempfile.TemporaryDirectory(dir=args.directory) as root:
        path = Path(root) / "frame.lz4"
        for w, h in [(321, 181), (1920, 1080), (3840, 2160)]:
            for name, frame in scenes(w, h):
                row = {"scene": name, "width": w, "height": h, "raw_bytes": len(frame),
                       **cpu_probe(frame, path, args.pairs)}
                row["fast_cpu_model"] = model(len(frame), row["lz4_bytes"], len(frame) / 8)
                if args.gpu:
                    row["hardware"] = hardware_probe(frame, path, args.pairs)
                print(json.dumps(row, allow_nan=False), flush=True)


if __name__ == "__main__":
    main()
