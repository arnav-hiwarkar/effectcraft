"""Adversarial paired receipts for the Linux placement experiment."""
import unittest

from fast_feed import CASES, REPEAT, screen


class Placement(unittest.TestCase):
    def setUp(self):
        self.rows = [
            dict(case=case, rep=i, threads=4, sha256="same", video={}, file_sha256="same",
                 frames_sha256=list(range(case[-1])), max_rss_kib=100,
                 binary="fast" if fast else "os", feed_requested=fast, feed_applied=fast,
                 process_s=1 if fast else 2, wall_s=.9 if fast else 1.9)
            for case in CASES for i in range(REPEAT) for fast in (False, True)
        ]

    def test_noop_and_missing_or_changed_samples_cannot_win(self):
        self.assertEqual(screen(self.rows)["status"], "trace required")
        self.assertEqual(screen(self.rows[:-1])["status"], "withhold")
        for change in (dict(feed_applied=False), dict(feed_requested=False), dict(frames_sha256=[])):
            changed = self.rows[:-1] + [dict(self.rows[-1], **change)]
            self.assertEqual(screen(changed)["status"], "withhold")
        with self.assertRaises(ValueError):
            screen(self.rows[:-1] + [dict(self.rows[-1], sha256="different")])

    def test_one_slow_scene_or_flat_process_wall_kills_a_stage_win(self):
        for row in self.rows:
            if row["feed_requested"] and row["case"] == CASES[-1]:
                row["process_s"] = 3
        self.assertEqual(screen(self.rows)["status"], "kill")
        for row in self.rows:
            row["process_s"] = 2
        self.assertEqual(screen(self.rows)["status"], "kill")
