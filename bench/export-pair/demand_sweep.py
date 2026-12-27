"""Separate the cost of planning from simulated upstream filter work."""
import json
from statistics import median
from time import perf_counter_ns

import numpy as np

from demand import Layer, area, plan
from demand_probe import compare, filtered


def sample(src, layer, canvas, windows, single, split):
    def apply(requests):
        for _, (x, y, r, s) in requests:
            filtered(src[y:s, x:r], layer.radius)

    def elapsed(requests):
        start = perf_counter_ns()
        apply(requests)
        return perf_counter_ns() - start

    apply(single)
    apply(split)
    savings, planning = [], []
    for k in range(9):
        start = perf_counter_ns()
        for _ in range(50):
            plan(layer, canvas, windows)
        planning.append((perf_counter_ns() - start) / 50)
        if k % 2:
            a, b = elapsed(single), elapsed(split)
        else:
            b, a = elapsed(split), elapsed(single)
        savings.append(a - b)
    saved, overhead = median(savings), median(planning)
    return dict(filter_saved_ns=saved, plan_ns=overhead,
                overhead_pass=saved > 0 and overhead <= saved * .1)


def sweep():
    canvas = (0, 0, 192, 128)
    src = np.random.default_rng(12).random((128, 192, 4))
    for gap in (0, 16, 128):
        windows = [(0, 0, 32, 32), (32+gap, 0, 64+gap, 32)]
        for radius in (0, 2, 8):
            layer = Layer((192, 128), radius=radius)
            single = plan(layer, canvas, [(0, 0, 64+gap, 32)])
            split = plan(layer, canvas, windows)
            diff, _ = compare(src, layer, canvas, windows, split)
            if diff:
                raise ValueError(f"{diff} differing pixels at gap {gap}, radius {radius}")
            ratio = area(single[0][1]) / sum(area(rect) for _, rect in split)
            yield dict(gap=gap, radius=radius, area_ratio=ratio,
                       **sample(src, layer, canvas, windows, single, split))


if __name__ == "__main__":
    print(json.dumps(list(sweep()), indent=2))
