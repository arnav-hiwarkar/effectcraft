import unittest

import numpy as np

from regions import inspect, parse_trace
from visibility import screen


class Regions(unittest.TestCase):
    def test_pointwise_suffixes_are_not_hits_or_extra_grades(self):
        _, events = parse_trace([
            "cpu_grade fallback=512 retry=2048",
            "cpu_grade layers=2 pixels=4096 window=false burn_dodge=false",
            "cpu_grade sparse_repair=256",
            "cpu_grade fallback=1024 retry=512",
            "cpu_grade sparse_repair=1",
            "cpu_grade fallback=33 retry=0",
        ], 64, 64, 2)
        self.assertEqual(events["grade_bailouts"], 3)
        self.assertEqual(events["grade_restarts"], 2)
        self.assertEqual(events["grade_fallback_pixels"], 1569)
        self.assertEqual(events["grade_repair_pixels"], 257)
        self.assertEqual(events["canvas_grade_pixels"], 4096)
        self.assertEqual(events["canvas_lookups"], 1)

    def test_sparse_repair_above_threshold_with_restart(self):
        # One miss every fifth pixel stays below the bailout density.
        misses = len(range(0, 4096, 5))
        _, events = parse_trace([
            f"cpu_grade sparse_repair={misses}",
            "cpu_grade fallback=512 retry=2048",
        ], 64, 64, 2)
        self.assertEqual(events["grade_repair_pixels"], 820)
        self.assertEqual(events["grade_restarts"], 1)
        self.assertEqual(events["grade_fallback_pixels"], 512)

    def test_dense_fallback_is_not_a_restart(self):
        _, events = parse_trace(["cpu_grade fallback=32768 retry=0"], 256, 128, 2)
        self.assertEqual(events["grade_restarts"], 0)
        self.assertEqual(events["grade_bailouts"], 1)

    def test_impossible_pointwise_events_fail(self):
        for fields in ("fallback=0 retry=512", "fallback=513 retry=512", "fallback=512 retry=1",
                       "fallback=512 retry=-1", "sparse_repair=-1", "sparse_repair=0"):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                parse_trace(["cpu_grade " + fields], 64, 64, 2)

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

    def test_failed_opacity_probe_does_not_hide_layers(self):
        _, counts = parse_trace([
            "cpu_footage_decline outcome=not_opaque",
            "cpu_footage job=Some(3) comp=4 tick=42 hidden=3",
        ], 8, 4, 2)
        self.assertEqual(counts["footage_decline_not_opaque"], 1)
        self.assertEqual(counts["footage_covers"], 1)
        self.assertEqual(counts["footage"], 3)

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

    def test_only_completed_draws_inside_shots_count(self):
        trace = ["cpu_band_batch job=7 frames=[2, 3]", "cpu_band_batch job=7 frames=[0, 1]"]
        for k in (1, 2):
            trace.extend([
                f"cpu_regions job=7 frame={k} count=2 pixels=8",
                f"split_census job=7 frame={k} box_px=16 planned_px=8 size=8x4 rects=Some([[0,0,2,2],[6,0,8,2]])",
            ])
        _, counts = parse_trace(trace, 8, 4, 4, bands=True, cuts=[2])
        self.assertEqual(counts["transitions"], 2)
        self.assertEqual(counts["split_draws"], 1)
        self.assertEqual(counts["saved_box_pixels"], 8)
        for invalid in (trace[1:], trace[:-1], trace[:-2] + trace[-1:], trace + [trace[2]],
                        [trace[0], trace[0], *trace[2:]], [line.replace("pixels=8", "pixels=4") for line in trace]):
            with self.assertRaises(ValueError):
                parse_trace(invalid, 8, 4, 4, bands=True)

    def test_visible_gaps_account_for_cold_cuts_and_a_bridge(self):
        old = np.zeros((512, 512, 3), dtype=np.uint8)
        rows = old.copy()
        rows[::128, :] = 1
        bridge = rows.copy()
        bridge[:, 0] = 1
        stats = screen([old, rows, rows, old, bridge], [3])
        self.assertEqual(stats["transitions"], 3)
        self.assertEqual(stats["grouped"], 1)
        self.assertEqual(stats["unchanged"], 1)
        self.assertLess(stats["grouped_px"], stats["box_px"])
        self.assertGreaterEqual(stats["grouped_px"], 2 * 512 * 512)

    def test_nested_demand_is_separate_from_warm_calls_and_actual_trim(self):
        _, counts = parse_trace([
            "cpu_skip job=Some(3) comp=4 tick=42 reason=nested_covered",
            "cpu_nested_warm job=Some(3) comp=4 tick=84",
            "cpu_nested_trim job=Some(3) before=256 after=256",
            "cpu_nested_trim job=Some(3) before=512 after=64",
        ], 640, 360, 6)
        self.assertEqual(counts["nested_covered"], 1)
        self.assertEqual(counts["nested_warm_calls"], 1)
        self.assertEqual(counts["nested_trim_calls"], 2)
        self.assertEqual(counts["nested_reductions"], 1)
        self.assertEqual(counts["nested_trim_pixels"], 448)
        with self.assertRaises(ValueError):
            parse_trace(["cpu_nested_trim job=Some(3) before=8 after=16"], 640, 360, 6)

    def test_reveal_checks_sample_time_even_when_workers_finish_out_of_order(self):
        warm = "cpu_nested_warm job=Some(3) comp=4 tick=84"
        skip = "cpu_skip job=Some(3) comp=4 tick=42 reason=nested_covered"
        parse_trace([warm, skip], 640, 360, 6, reveal_tick=84)
        for boundary in (42, 85):
            with self.assertRaises(ValueError):
                parse_trace([warm, skip], 640, 360, 6, reveal_tick=boundary)

    def test_truncated_or_duplicate_proofs_are_not_holds(self):
        row = "split_census job=1 frame=1 box_px=0 planned_px=0 size=8x4 rects=Some([])"
        for lines in ([row, row], [row[:-1]], []):
            with self.assertRaises(ValueError):
                parse_trace(lines, 8, 4, 2)


if __name__ == "__main__":
    unittest.main()
