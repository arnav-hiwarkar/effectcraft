"""Original procedural transition controls for the long export census."""
import os
import unittest
from unittest.mock import patch

import numpy as np

from census import check_transition, verify_output
from run import cpu_metrics, job_env


class Census(unittest.TestCase):
    def test_cpu_utilization_uses_process_lifetime_instead_of_export_clock(self):
        row = dict(case=("moving", "raw", 640, 360, 60), cpu_s=3, process_s=2, wall_s=1)
        metrics = cpu_metrics(row)
        self.assertEqual(metrics["process_average_cores"], 1.5)
        self.assertEqual(metrics["process_cpu_ms_per_frame"], 50)

    def test_compressed_outputs_cannot_freeze_or_change_an_interior_frame(self):
        baseline = dict(video={"pix_fmt": "yuv420p"}, frames_sha256=list("abcde"))
        verify_output(baseline, None)
        for samples in ("abbde", "abxde"):
            with self.assertRaises(ValueError):
                verify_output(dict(baseline, frames_sha256=list(samples)), baseline)
        with self.assertRaises(ValueError):
            verify_output(dict(baseline, frames_sha256=list("aabde")), None)

    def test_only_the_requested_switch_can_reach_the_child(self):
        with patch.dict(os.environ, EFFECTCRAFT_TESSERA="0", EFFECTCRAFT_TESSERA_TILES="1",
                        EFFECTCRAFT_VIDEO_HELPER="unexpected"):
            def switches(**options):
                return {k: v for k, v in job_env(2, **options).items() if k.startswith("EFFECTCRAFT_")}

            self.assertEqual(switches(), {})
            self.assertEqual(switches(tessera=True), {"EFFECTCRAFT_TESSERA": "1"})

    def test_far_apart_changes_need_both_vacated_edges(self):
        def corners(x, y):
            frame = np.zeros((360, 640, 3), dtype=np.uint8)
            frame[4:36, x:x+32, 0] = 255
            frame[-36:-4, y:y+32, 1] = 255
            return frame

        before = corners(4, 600)
        after = corners(6, 598)
        check_transition("corners", before, after)
        for broken in [corners(6, 600), np.maximum(before, after)]:
            with self.assertRaises(ValueError):
                check_transition("corners", before, broken)

    def test_integer_scroll_checks_overlap_and_new_rows(self):
        a = np.arange(24 * 8 * 3, dtype=np.uint8).reshape(24, 8, 3)
        for scene, step in (("scroll", 2), ("scroll-odd", 3)):
            before, after = a[:16], a[step:step+16]
            check_transition(scene, before, after)
            for row in (0, -1):
                broken = after.copy()
                broken[row] = before[row]
                with self.assertRaises(ValueError):
                    check_transition(scene, before, broken)

    def test_fractional_motion_cannot_snap_or_drift(self):
        a = np.arange(24 * 8 * 3, dtype=np.uint8).reshape(24, 8, 3)
        half = (a[2:18].astype(float) + a[3:19]) / 2
        check_transition("scroll-half", half, a[5:21], a[:16])
        for previous, current in [(a[2:18], a[5:21]), (half, a[6:22])]:
            with self.assertRaises(ValueError):
                check_transition("scroll-half", previous, current, a[:16])

    def test_dense_rejects_a_frozen_band(self):
        a = np.zeros((20, 32, 3), dtype=np.uint8)
        b = a + 1
        check_transition("dense", a, b)
        b[:2] = 0
        with self.assertRaises(ValueError):
            check_transition("dense", a, b)


if __name__ == "__main__":
    unittest.main()
