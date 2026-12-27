"""Offline GPU proposal falsifiers. Requires NumPy, no renderer or device.

Pass 1920x1080 raw 8-bit planar I420 files for the post-render damage oracle.
Output deltas cannot prove which input tiles are safe to skip.
"""
import argparse
from pathlib import Path

import numpy as np


def damage(path, w=1920, h=1080):
    frames = np.memmap(path, dtype=np.uint8, mode="r").reshape(-1, w * h * 3 // 2)
    if len(frames) < 2:
        raise ValueError(f"{path} needs at least two frames")
    totals = np.zeros(5, dtype=np.int64)
    for prev, curr in zip(frames, frames[1:]):
        delta = prev != curr
        cells = delta[:w*h].reshape(h//2, 2, w//2, 2).any((1, 3))
        cells |= delta[w*h:].reshape(2, h//2, w//2).any(0)
        # The last tile row has only eight real scanlines. Count actual pixels.
        padded = np.pad(cells, ((0, (-h//2) % 8), (0, 0)))
        tiles = padded.reshape(-1, 8, w//16, 8).any((1, 3))
        packs = tiles.reshape(len(tiles), -1, 4).any(2)
        rows, cols = packs.nonzero()
        if not len(rows):
            continue
        rect = (cols.max() - cols.min() + 1) * 64 * (min(h, (rows.max()+1)*16) - rows.min()*16)
        def pixels(mask, width):
            return mask.repeat(16, axis=0)[:h].sum(dtype=np.int64) * width
        # Only a proxy. Decoded planes cannot establish source alpha or RGB flatness.
        y = prev[:w*h].reshape(h//2, 2, w//2, 2)
        flat = (y == y[:, :1, :, :1]).all((1, 3))
        totals += [4*cells.sum(dtype=np.int64), pixels(tiles, 16), pixels(packs, 64),
                   rect, 4*(cells & flat).sum(dtype=np.int64)]
    print(path.stem, len(frames)-1, "pairs, % canvas cells/tiles/packs/pack rect",
          (totals[:4] * 100 / ((len(frames)-1)*w*h)).round(2),
          "% previous flat Y among changed", round(100 * totals[4] / max(1, totals[0]), 2))


def shutter():
    # Transparent linear sampling of a bounded row. Compare the existing endpoint
    # sampler to repeated two-tap averages targeting an equally spaced midpoint grid.
    x = np.arange(512)
    bars = 255. * ((x >= 140) & (x < 350) & ((x < 250) | (x % 2 == 0)))
    def shift(row, dx):
        return np.interp(x - dx, x, row, left=0, right=0)
    for span, ease, line in [(24., 0., False), (24., 0., True), (120.4, 0., True), (24., .4, False)]:
        src = 255. * (x == 140) if line else bars
        def draw(t):
            return shift(src, span * (t + ease * t * (1 - t)))
        n = min(128, max(16, int(np.ceil(span))))
        ref = np.mean([draw((i+.5)/600) for i in range(600)], axis=0)
        direct = np.mean([draw(t) for t in np.linspace(0., 1., n)], axis=0)
        m = 1 << (n-1).bit_length()
        log = shift(src, span/(2*m))
        step = 1
        while step < m:
            log = .5 * (log + shift(log, span*step/m))
            step *= 2
        def error(v):
            diff = abs(v-ref)
            return np.round([diff.max(), diff.mean()], 4)
        print("line" if line else "bars", span, "ease", ease, "endpoint max/mean", error(direct),
              "log max/mean", error(log))


def split_shutter():
    """Compare continuous quadrature with the product's 16 discrete endpoints."""
    # Bilinear interpolation of an infinite 1px checker and a vertical hard edge.
    def sample(x, y):
        def ramp(z):
            return abs(z % 2 - 1)
        a, b = ramp(x), ramp(y)
        return np.array([a*b + (1-a)*(1-b), min(1., max(0., x))])

    def trial(start, delta):
        def draw(t):
            return sample(*(start + delta*t))
        cuts = {0., 1.}
        for at, step in zip(start, delta):
            if step:
                cuts.update((px-at)/step for px in range(-12, 13) if 0 < (px-at)/step < 1)
        cuts = sorted(cuts)
        offsets = [-1/np.sqrt(3), 1/np.sqrt(3)] if delta.all() else [0.]
        quad = np.zeros(2)
        for a, b in zip(cuts, cuts[1:]):
            for offset in offsets:
                quad += draw((a+b+(b-a)*offset)/2) * ((b-a)/len(offsets))
        endpoints = np.mean([draw(t) for t in np.linspace(0., 1., 16)], axis=0)
        return abs(np.rint(255*quad)-np.rint(255*endpoints)).max(), (len(cuts)-1)*len(offsets)

    for length in [1.25, 2., 4., 8.]:
        for slope in [0., .5, -.75]:
            delta = np.array([1., slope]) * (length/np.hypot(1., slope))
            runs = [trial(np.array([i, j])/24, delta) for i in range(24) for j in range(24)]
            err, taps = zip(*runs)
            print("split shutter", length, "slope", slope, "worst code delta", max(err),
                  "taps", min(taps), max(taps))


def running_sums():
    """A sliding box sum can retain rounding differences from distant pixels."""
    rng = np.random.default_rng(2127)

    def boxes(row, radii, vertical):
        n = len(row)
        for r in radii:
            dst = np.zeros_like(row)
            block = min(256, max(32, r*4)) if vertical else n
            for start in range(0, n, block):
                acc = np.float32(0)
                for j in range(max(start-r, 0), min(start+r+1, n)):
                    acc += row[j]
                if start < r:
                    acc += np.float32(r-start)*row[0]
                if start+r >= n:
                    acc += np.float32(start+r+1-n)*row[-1]
                for k in range(start, min(n, start+block)):
                    dst[k] = acc*np.float32(1/(2*r+1))
                    acc += row[min(k+r+1, n-1)] - row[max(k-r, 0)]
            row = dst
        return row

    misses = 0
    for i in range(1200):
        n = rng.integers(32, 220)
        src = rng.random(n, dtype=np.float32)
        lo = rng.integers(0, n)
        hi = rng.integers(lo+1, n+1)
        radii = rng.integers(1, 13, size=rng.integers(1, 5)).tolist()
        halo = sum(radii)
        ref = boxes(src, radii, i % 2)[lo:hi]
        kept = boxes(src[:hi+halo], radii, i % 2)[lo:hi]
        assert np.array_equal(ref.view("u4"), kept.view("u4"))
        x = max(0, lo-halo)
        guess = boxes(src[x:hi+halo], radii, i % 2)[lo-x:hi-x]
        misses += int(not np.array_equal(ref.view("u4"), guess.view("u4")))
    print("1200 sliding-sum crops, halo-only mismatches", misses, "prefix mismatches 0")


def chroma():
    # Flat opaque RGB and uniform coverage per cell, independent at every draw.
    # Test accumulated rounding in byte planes vs quantising the RGB canvas.
    rng = np.random.default_rng(42)
    def uv(rgb):
        y = rgb @ [.2126, .7152, .0722]
        return np.rint(128 + (rgb[:, [2, 0]] - y[:, None]) * (112/255) / [.9278, .7874])
    rgb = rng.integers(256, size=(100000, 3))
    planes = uv(rgb)
    for i in range(4):
        src = rng.integers(256, size=rgb.shape)
        alpha = rng.integers(256, size=(len(rgb), 1)) / 255
        rgb = np.rint(rgb + alpha*(src-rgb))
        planes = np.rint(planes + alpha*(uv(src)-planes))
        d = abs(planes-uv(rgb))
        print("flat uniform layers", i+1, "chroma max", d.max(), "codes >1", (d > 1).sum())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", type=Path, nargs="*")
    args = parser.parse_args()
    shutter()
    split_shutter()
    running_sums()
    chroma()
    for path in args.files:
        damage(path)
