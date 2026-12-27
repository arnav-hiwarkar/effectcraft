"""Original procedural transition controls for the long export census."""
import os
import unittest
from unittest.mock import patch

import numpy as np

from census import check_transition
from run import job_env


class Census(unittest.TestCase):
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
