"""Spatial input-demand oracle for export-pair damage footprints.

Rectangles are half-open. Inverse affine rows map output pixel indices to
source sample indices (integer centres). Reach is in source pixels, before
bilinear sampling. This models bounded filters, never running-sum prefixes.
"""
from dataclasses import dataclass
from math import floor, isfinite


@dataclass(frozen=True)
class Layer:
    size: tuple
    inverse: tuple = (1, 0, 0, 0, 1, 0)
    radius: int | None = 0  # None means unproved input reach
    matte: tuple | None = None  # proven output support of a normal matte
    inverted: bool = False


def intersect(a, b):
    x, y, r, s = max(a[0], b[0]), max(a[1], b[1]), min(a[2], b[2]), min(a[3], b[3])
    return (x, y, r, s) if x < r and y < s else None


def area(rect):
    return (rect[2] - rect[0]) * (rect[3] - rect[1]) if rect else 0


def input_rect(layer, output):
    """Conservative local read window, or None for transparent output."""
    if layer.matte is not None and not layer.inverted:
        output = intersect(output, layer.matte)
        if output is None:
            return None
    full = (0, 0, *layer.size)
    radius = layer.radius
    if radius is None or not all(map(isfinite, layer.inverse)):
        return full
    if radius < 0:
        raise ValueError("negative filter radius")
    x, y, right, bottom = output
    a, b, c, d, e, f = layer.inverse
    corners = [(i, j) for i in (x, right - 1) for j in (y, bottom - 1)]
    u = [a*i + b*j + c for i, j in corners]
    v = [d*i + e*j + f for i, j in corners]
    if not all(map(isfinite, u + v)):
        return full
    # Clip valid filtered samples before expanding. A sample beyond the
    # source is transparent even when its filter halo would touch the source.
    taps = intersect(full, (floor(min(u)), floor(min(v)), floor(max(u)) + 2, floor(max(v)) + 2))
    if taps is None:
        return None
    l, t, r, s = taps
    return intersect(full, (l - radius, t - radius, r + radius, s + radius))


def plan(layer, canvas, footprints):
    """Use regions.parse_trace row[2]. Missing proof or shot start costs full output.

    Charge duplicated halos on separate requests. Materialize once if the
    requests together cost as much as the full input.
    """
    outputs = [canvas] if footprints is None else footprints
    requests = []
    full = (0, 0, *layer.size)
    for output in outputs:
        if intersect(canvas, output) != tuple(output):
            raise ValueError("invalid damage")
        rect = input_rect(layer, output)
        if rect:
            requests.append((output, rect))
    if sum(area(rect) for _, rect in requests) >= area(full):
        return [(canvas, full)]
    return requests
