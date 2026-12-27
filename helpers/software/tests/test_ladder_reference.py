"""Synthetic checks for mixed content and text on a single presentation tick."""
import unittest

from ladder_reference import check_quality, schedule


class LadderReference(unittest.TestCase):
    def test_one_text_dip_survives_better_mean_and_clean_seams(self):
        loss = [-2, -1, 0.001, 0]
        check_quality(loss, {1: -1}, False)
        with self.assertRaisesRegex(ValueError, "text"):
            check_quality(loss, {1: -1}, True)

    def test_screen_receipt_never_requests_reduced_width(self):
        rows = "classified\t0\t2\t1\nclassified\t2\t1\t0"
        runs, hints = schedule(rows, True, False, 3)
        self.assertEqual(hints, [(0, 2, 1), (2, 1, 0)])
        self.assertEqual(runs, [(0, 2, 8), (2, 1, 8)])
        with self.assertRaises(ValueError):
            schedule(rows, False, False, 3)
