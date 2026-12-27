"""Synthetic checks for mixed content and text on a single presentation tick."""
import unittest

from ladder_reference import boundaries, check_quality, schedule


class LadderReference(unittest.TestCase):
    def test_one_text_dip_survives_better_mean_and_clean_seams(self):
        loss = [-2, -1, 0.001, 0]
        check_quality(loss, {1: -1}, False)
        with self.assertRaisesRegex(ValueError, "text"):
            check_quality(loss, {1: -1}, True)

    def test_screen_receipt_never_requests_reduced_width(self):
        rows = "classified\t0\t2\t1\nclassified\t2\t1\t0"
        runs, hints = schedule(rows, True, False, [(0, 2), (2, 1)])
        self.assertEqual(hints, [(0, 2, 1), (2, 1, 0)])
        self.assertEqual(runs, [(0, 2, 8), (2, 1, 8)])
        with self.assertRaises(ValueError):
            schedule(rows, False, False, [(0, 2), (2, 1)])

    def test_ripple_moves_the_independent_control_and_candidate_seams(self):
        before = "requested\t0\t3\t8\nrequested\t3\t4\t8\nrequested\t7\t1\t8"
        after = "requested\t0\t4\t8\nrequested\t4\t4\t8\nrequested\t8\t1\t8"
        for control in (False, True):
            schedule(before, False, control, boundaries((3, 7), 8, 6))
            schedule(after, False, control, boundaries((4, 8), 9, 6))
            for stale in (before, "requested\t0\t6\t8\nrequested\t6\t3\t8", "requested\t0\t9\t8"):
                with self.assertRaisesRegex(ValueError, "boundaries"):
                    schedule(stale, False, control, boundaries((4, 8), 9, 6))

    def test_rejects_noninterior_unordered_short_or_overlong_shots(self):
        for cuts in ((0, 4), (1, 5), (4, 4), (4, 3), (3, 4), (6,), (2,), (4, 9), (5, 10)):
            with self.subTest(cuts=cuts), self.assertRaises(ValueError):
                boundaries(cuts, 9, 5)
