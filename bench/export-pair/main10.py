"""Diagnose one Main10 pair independently of the export packer. Needs NumPy."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

import numpy as np


def planes(rgb):
    """Limited BT.709 using double precision, 2×2 mean before chroma quantization."""
    r, g, b = np.moveaxis(rgb, -1, 0)
    y = r * 0.2126 + g * 0.7152 + b * 0.0722
    n, h, w = y.shape

    def chroma(delta, scale):
        cells = delta.reshape(n, h // 2, 2, w // 2, 2).mean(axis=(2, 4))
        return np.floor(512.5 + 448 * cells / scale)

    return np.floor(64.5 + 876 * y), chroma(b - y, 1 - 0.0722), chroma(r - y, 1 - 0.2126)


def reference(path, w, h, frames):
    data = path.read_bytes()
    if len(data) != 12 + w * h * frames * 20:
        raise ValueError("reference size does not match frame geometry")
    bg = np.frombuffer(data, "<f4", 3).astype(np.float64)
    records = np.frombuffer(data, dtype=[("rgba", "<f4", (h, w, 4)), ("old", "u1", (h, w, 4))], offset=12)
    rgba = records["rgba"].astype(np.float64)
    if not np.isfinite(rgba).all() or not np.isfinite(bg).all():
        raise ValueError("non-finite input")
    alpha = rgba[..., 3:]
    if np.any((alpha < 0) | (alpha > 1)):
        raise ValueError("out-of-range coverage")
    rgb = np.clip(rgba[..., :3] + bg * (1 - alpha), 0, 1)
    old = records["old"][..., :3].astype(np.float64) / 255
    deep = planes(rgb)
    summary = dict(reference_sha256=hashlib.sha256(data).hexdigest(), background=bg.tolist(),
                   alpha_range=[float(alpha.min()), float(alpha.max())],
                   nonopaque=int(np.count_nonzero(alpha < 1)),
                   rgb_off_u8_grid=int(np.count_nonzero(np.abs(rgb * 255 - np.rint(rgb * 255)) > 1e-4)),
                   reference_ranges=[[int(p.min()), int(p.max())] for p in deep])
    return deep, planes(old), summary


def decode(movie, w, h, frames):
    probe = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0", "-of", "json",
                                     "-show_entries", "stream=width,height,codec_name,pix_fmt,color_space,color_transfer,color_primaries,color_range",
                                     movie], timeout=60)
    stream, = json.loads(probe)["streams"]
    expected = dict(width=w, height=h, codec_name="hevc", pix_fmt="yuv420p10le", color_range="tv",
                    color_space="bt709", color_primaries="bt709", color_transfer="bt709")
    if stream != expected:
        raise ValueError(stream)
    raw = subprocess.check_output(["ffmpeg", "-v", "error", "-xerror", "-threads", "1", "-i", movie,
                                   "-map", "0:v:0", "-fps_mode", "passthrough", "-threads", "1",
                                   "-pix_fmt", "yuv420p10le", "-f", "rawvideo", "-"], timeout=120)
    pixels = w * h
    if len(raw) != 3 * pixels * frames:
        raise ValueError("unexpected decoded length")
    hashes = [hashlib.sha256(raw[k:k+3*pixels]).hexdigest() for k in range(0, len(raw), 3*pixels)]
    words = np.frombuffer(raw, "<u2").reshape(frames, -1)
    if words.max() > 1023:
        raise ValueError("decoder returned non-10-bit words")
    y, u, v = np.split(words, [pixels, pixels * 5 // 4], axis=1)
    return (y.reshape(-1, h, w), u.reshape(-1, h // 2, w // 2), v.reshape(-1, h // 2, w // 2)), stream, hashes


def score(samples, target):
    results = {}
    for name, plane, ref in zip("YUV", samples, target):
        err = plane.astype(np.float64) - ref
        mse = np.mean(err ** 2, axis=(1, 2))

        def psnr(v):
            return float(10 * np.log10(1023 ** 2 / v)) if v else "lossless"

        results[name] = dict(psnr_db=psnr(mse.mean()), worst_frame_db=psnr(mse.max()),
                             per_frame_db=[psnr(v) for v in mse], mean_error_codes=float(err.mean()),
                             max_error_codes=int(np.max(np.abs(err))))
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("movies", nargs="+", type=Path)
    parser.add_argument("--size", nargs=2, type=int, default=[640, 360])
    parser.add_argument("--frames", type=int, default=6)
    args = parser.parse_args()
    w, h = args.size
    if w % 2 or h % 2 or min(w, h, args.frames) < 1:
        parser.error("expected positive even geometry and a positive frame count")
    deep, old, summary = reference(args.reference, w, h, args.frames)
    summary["dithered_vs_deep"] = score(old, deep)
    summary["results"] = {}
    for path in args.movies:
        pixels, stream, hashes = decode(path, w, h, args.frames)
        if path.name in summary["results"]:
            parser.error("use unique movie names")
        summary["results"][path.name] = dict(bytes=path.stat().st_size, stream=stream, frames_sha256=hashes,
                                             vs_deep=score(pixels, deep), vs_dithered=score(pixels, old))
    print(json.dumps(summary, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
