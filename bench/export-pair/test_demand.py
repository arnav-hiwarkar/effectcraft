import unittest
from dataclasses import replace

import numpy as np

from demand import Layer, plan
from demand_probe import compare, probe


class DemandTest(unittest.TestCase):
    def test_unknown_damage_is_not_a_hold(self):
        layer = Layer((64, 48), radius=None)
        canvas = (0, 0, 64, 48)
        self.assertFalse(plan(layer, canvas, []))
        self.assertEqual(plan(layer, canvas, None), plan(layer, canvas, [(5, 4, 6, 5)]))
        self.assertEqual(plan(layer, canvas, None), [(canvas, canvas)])

    def test_missing_halo_and_wrong_matte_direction_are_detected(self):
        canvas = (0, 0, 64, 48)
        src = np.ones((48, 64, 4))
        windows = [(10, 10, 40, 30)]
        layer = Layer((64, 48), radius=3, matte=(20, 15, 25, 20), inverted=True)
        for candidate in (replace(layer, radius=0), replace(layer, inverted=False)):
            requests = plan(candidate, canvas, windows)
            self.assertGreater(compare(src, layer, canvas, windows, requests)[0], 0)

    def test_affine_edges_and_overlapping_windows(self):
        rng = np.random.default_rng(120)
        canvas = (0, 0, 31, 23)
        src = rng.random((27, 33, 4))
        for k in range(256):
            a, b, d, e = rng.uniform(-1.5, 1.5, 4)
            c, f = rng.uniform(-8, 24, 2)
            layer = Layer((33, 27), (a, b, c, d, e, f), k % 5,
                          None if k % 3 == 0 else (5, 7, 28, 21), bool(k % 2))
            windows = [(0, 0, 10, 8), (8, 5, 17, 12), (30, 22, 31, 23)]
            diff, _ = compare(src, layer, canvas, windows, plan(layer, canvas, windows))
            self.assertEqual(diff, 0, (k, layer))

    def test_corpus_parity_and_separated_damage(self):
        rows = {row["scene"]: row for row in probe()["cases"]}
        for row in rows.values():
            self.assertEqual(row["diff_px"], 0, row)
        corners = rows["corners"]
        self.assertLess(corners["requested_px"], corners["single_crop_px"])
        for name in ("overlap", "global", "large-halo"):
            self.assertEqual(rows[name]["requested_px"], rows[name]["input_px"])
