import unittest

import numpy as np

from regions import inspect, parse_trace


class Regions(unittest.TestCase):
    def test_unordered_overlap_and_confirmed_culls(self):
        prefix = "split_census job=3 frame="
        rows, counts = parse_trace([
            prefix + "2 box_px=0 planned_px=0 size=8x4 rects=Some([])",
            "cpu_cover job=Some(3) comp=4 tick=42 candidates=8 overwritten=2 solid=3",
            "cpu_footage job=Some(3) comp=4 tick=42 hidden=1",
            prefix + "1 box_px=16 planned_px=16 size=8x4 rects=Some([[0, 0, 6, 2], [4, 0, 8, 2]])",
        ], 8, 4, 3)
        old = np.zeros((4, 8, 3), dtype=np.uint8)
        new = old.copy()
        new[1, 7] = 1
        shot, = inspect([old, new, new], rows, [])
        self.assertEqual(shot["union_px"], 32 + 16)
        self.assertEqual(shot["complete"], 2)
        self.assertEqual(counts["overwritten"] + counts["solid"] + counts["footage"], 6)

    def test_vacated_edge_is_checked_but_a_cut_starts_fresh(self):
        old = np.zeros((4, 8, 3), dtype=np.uint8)
        old[:, 0] = 255
        new = np.flip(old, axis=1)
        rows = {1: (8, 8, [[6, 0, 8, 4]])}
        with self.assertRaisesRegex(ValueError, "outside damage"):
            inspect([old, new], rows, [])
        shots = inspect([old, new, new, new], {**rows, 2: (32, 32, None)}, [1])
        self.assertEqual(shots[1]["unknown"], 1)
        self.assertEqual(shots[1]["missing"], 1)
        self.assertEqual(shots[1]["union_px"], 3 * 32)

    def test_a_full_canvas_lookup_does_not_count_as_window_fusion(self):
        _, events = parse_trace([
            "cpu_grade layers=2 pixels=76800 window=false",
            "cpu_grade layers=1 pixels=5100 window=true",
            "cpu_hold job=Some(3) comp=2 tick=40 hidden=20",
        ], 320, 240, 6)
        self.assertEqual(events["window_fused_runs"], 0)
        self.assertEqual(events["canvas_fused_runs"], 1)
        self.assertEqual(events["cover_keys"], 1)
        self.assertEqual(events["passes"], 0)

    def test_truncated_or_duplicate_proofs_are_not_holds(self):
        row = "split_census job=1 frame=1 box_px=0 planned_px=0 size=8x4 rects=Some([])"
        for lines in ([row, row], [row[:-1]], []):
            with self.assertRaises(ValueError):
                parse_trace(lines, 8, 4, 2)


if __name__ == "__main__":
    unittest.main()
