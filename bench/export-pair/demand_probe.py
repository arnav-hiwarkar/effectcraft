"""Run the synthetic spatial demand oracle with python3 -B demand_probe.py."""
from dataclasses import replace
import json
from statistics import median

import numpy as np

from demand import Layer, area, plan
import regions


def filtered(src, radius):
    if radius is None:
        return src[::-1, ::-1]  # nonlocal control
    if not radius:
        return src
    padded = np.pad(src, ((radius, radius), (radius, radius), (0, 0)))
    h, w = src.shape[:2]
    # Fixed summation order independent of crop origin.
    span = range(2 * radius + 1)
    rows = sum(padded[:, i:i+w] for i in span)
    return sum(rows[i:i+h] for i in span) / len(span)**2


def draw(src, layer, output, rect):
    """Evaluate just the supplied input crop. No reads from adjacent pixels."""
    l, t, r, s = rect
    pixels = filtered(src[t:s, l:r], layer.radius)
    x, y, right, bottom = output
    j, i = np.mgrid[y:bottom, x:right]
    a, b, c, d, e, f = layer.inverse
    u, v = a*i + b*j + c, d*i + e*j + f
    ix, iy = np.floor(u).astype(int), np.floor(v).astype(int)
    du, dv = u - ix, v - iy
    result = np.zeros((*u.shape, 4))
    for yy, wy in ((iy, 1-dv), (iy+1, dv)):
        for xx, wx in ((ix, 1-du), (ix+1, du)):
            valid = (xx >= l) & (xx < r) & (yy >= t) & (yy < s)
            result[valid] += pixels[yy[valid]-t, xx[valid]-l] * (wx*wy)[valid, None]
    if layer.matte is not None:
        mx, my, mr, ms = layer.matte
        inside = (i >= mx) & (i < mr) & (j >= my) & (j < ms)
        result[inside == layer.inverted] = 0
    return result


def compare(src, layer, canvas, footprints, requests):
    """A local edit reveals the layer only inside the supplied output windows."""
    full = draw(src, layer, canvas, (0, 0, *layer.size))
    visible = np.zeros(full.shape[:2], bool)
    for x, y, r, s in [canvas] if footprints is None else footprints:
        visible[y:s, x:r] = True
    full[~visible] = 0
    actual = np.zeros_like(full)
    for output, rect in requests:
        x, y, r, s = output
        actual[y:s, x:r] = draw(src, layer, output, rect)
    actual[~visible] = 0  # full-materialization fallback still applies the edit mask
    return int(np.any(actual != full, axis=2).sum()), full


def cases():
    body = Layer((192, 128))
    patch = [(40, 26, 90, 70)]
    corners = [(0, 0, 34, 32), (158, 96, 192, 128)]
    yield "corners", "sparse", body, corners
    yield "subpixel", "sparse", replace(body, inverse=(1, 0, -.75, 0, 1, .25)), patch
    yield "pip", "sparse", Layer((96, 64), (2, 0, -80, 0, 2, -52)), patch
    yield "masked", "sparse", replace(body, matte=(10, 20, 90, 70)), None
    yield "cropped-precomp", "sparse", Layer((320, 240), (1, 0, 81, 0, 1, 59), 2), None
    yield "rotated", "sparse", replace(body, inverse=(.8, -.6, 70, .6, .8, -48), radius=3), patch
    card = Layer((120, 90), (1, 0, -36, 0, 1, -19), matte=(96, 34, 176, 94))
    yield "matte", "matte", card, None
    yield "matte-blur", "matte", replace(card, radius=4), None
    yield "matte-shift", "matte", replace(card, inverse=(1, 0, -76, 0, 1, -19)), None
    yield "matte-inverted", "matte", replace(card, inverted=True), None
    yield "dense", "control", body, None
    yield "cut", "cuts-only", replace(body, radius=2), None
    yield "global", "control", replace(body, radius=None), patch
    yield "overlap", "control", replace(body, radius=8), [(0, 0, 140, 128), (64, 0, 192, 128)]
    yield "large-halo", "control", replace(body, radius=32), [(28, 28, 164, 100)]


def probe():
    canvas = (0, 0, 192, 128)
    rng = np.random.default_rng(12)
    groups = {"sparse": [], "matte": []}
    rows = []
    for name, group, layer, windows in cases():
        w, h = layer.size
        src = rng.random((h, w, 4))
        requests = plan(layer, canvas, windows)
        diff, frame = compare(src, layer, canvas, windows, requests)
        if not np.any(frame):
            raise ValueError(f"empty proof for {name}")
        # Reuse export-pair's chroma-aligned footprint and exterior check.
        if windows is not None:
            regions.inspect([np.zeros_like(frame), frame], {1: (area(canvas), area(canvas), windows)}, ())
        cost = sum(area(rect) for _, rect in requests)
        # Strong control: one local crop for the enclosing output box with
        # matte support and halo already known. Only disjoint windows can win.
        box = None
        if windows is not None:
            x, y, r, s = zip(*windows)
            box = [(min(x), min(y), max(r), max(s))]
        single = sum(area(rect) for _, rect in plan(layer, canvas, box))
        ratio = w*h / cost
        if group in groups:
            groups[group].append(ratio)
        rows.append(dict(scene=name, group=group, regime="cold" if windows is None else "iterative",
                         input_px=w*h, requested_px=cost, single_crop_px=single, diff_px=diff))
    medians = {key: median(values) for key, values in groups.items()}
    target = [row for row in rows if row["group"] in groups]
    return dict(cases=rows, full_input_medians=medians,
                single_crop_median=median(row["single_crop_px"]/row["requested_px"] for row in target),
                full_input_kill=any(row["diff_px"] for row in rows) or min(medians.values()) < 1.3)


if __name__ == "__main__":
    print(json.dumps(probe(), indent=2))
