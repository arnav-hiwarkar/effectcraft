"""Screen raw RGB movies for gaps in visible changes, independently of renderer traces."""
import argparse
from collections import Counter
import json
from pathlib import Path

import numpy as np

from regions import decoded
from run import decode, digest


def visible_bands(changed):
    """Group adjacent occupied chroma cells with a one-cell halo on each side."""
    h, w = changed.shape
    cells = changed.reshape(h // 2, 2, w // 2, 2).any(axis=(1, 3))
    if not cells.any():
        return 0, 0, 0

    def spans(mask):
        # Expand by one cell without wrapping across the image boundary.
        padded = mask.copy()
        padded[1:] |= mask[:-1]
        padded[:-1] |= mask[1:]
        return np.flatnonzero(np.diff(padded, prepend=False, append=False)).reshape(-1, 2)

    rows, cols = spans(cells.any(axis=1)), spans(cells.any(axis=0))
    box = int((rows[-1, 1] - rows[0, 0]) * (cols[-1, 1] - cols[0, 0]) * 4)
    best, count = box, 1
    for groups, view in ((rows, cells), (cols, cells.T)):
        if box < 65536 or not 2 <= len(groups) <= 4:
            continue
        pixels = 0
        for start, end in groups:
            extent = spans(view[start:end].any(axis=0))
            pixels += int((end - start) * (extent[-1, 1] - extent[0, 0]) * 4)
        if pixels < best and 3 * pixels < 2 * box:
            best, count = pixels, len(groups)
    return box, best, count


def screen(frames, cuts):
    stats = Counter(transitions=0, unchanged=0, grouped=0, box_px=0, grouped_px=0)
    previous = None
    for k, frame in enumerate(frames):
        if previous is None or k in cuts:
            stats["box_px"] += frame.shape[0] * frame.shape[1]
            stats["grouped_px"] += frame.shape[0] * frame.shape[1]
        else:
            box, cost, groups = visible_bands(np.any(frame != previous, axis=2))
            stats["transitions"] += 1
            stats["unchanged"] += groups == 0
            stats["grouped"] += groups > 1
            stats["box_px"] += box
            stats["grouped_px"] += cost
        previous = frame
    return stats


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("movie", type=Path)
    parser.add_argument("width", type=int)
    parser.add_argument("height", type=int)
    parser.add_argument("frames", type=int)
    parser.add_argument("--cuts", type=int, nargs="*", default=[])
    args = parser.parse_args()
    w, h, n = args.width, args.height, args.frames
    if min(w, h) <= 0 or (w | h) & 1 or n < 2:
        parser.error("expected even RGB geometry and at least two frames")
    if args.cuts != sorted(set(args.cuts)) or any(not 0 < k < n for k in args.cuts):
        parser.error("cuts must be strictly increasing interior frame indices")
    info, hashes = decode(args.movie, (w, h), "raw", False)
    if info["pix_fmt"] != "rgb24" or len(hashes) != n:
        raise ValueError("expected complete RGB24 movie")
    result = screen(decoded(args.movie, hashes, w, h), args.cuts)
    print(json.dumps(dict(movie=args.movie.name, sha256=digest(args.movie), frames=n,
                          unique_rgb=len(set(hashes)), cuts=args.cuts, visible_model=result)))
