import unittest
from unittest.mock import patch

import jpegxs_cache as cache


class CacheTest(unittest.TestCase):
    def test_strict_break_even_and_cold_fill(self):
        pairs = [(8, 2)]
        self.assertLess(cache.crossover(pairs, 6, 0)["net_ms"], 0)
        tied = cache.crossover(pairs, 6, 2)
        self.assertTrue(tied["kill"])
        self.assertFalse(cache.crossover(pairs, 6, tied["hits_to_win_all_samples"])["kill"])
        self.assertIsNone(cache.crossover(pairs, 2, 100)["hits_to_win_all_samples"])

    def test_correlated_costs_stay_paired(self):
        pairs = [(1, 20), (20, 1), (1, 1)]
        result = cache.crossover(pairs, 10, 1)
        self.assertTrue(result["kill"])
        self.assertIsNone(result["hits_to_win_all_samples"])

    @patch("jpegxs_cache.roundtrip")
    def test_single_bad_read_vetoes_reuse(self, codec):
        _, frame = next(cache.scenes(64, 64))
        changed = frame.copy()
        changed[0, 0, 0] += 1
        codec.side_effect = [(changed, frame.nbytes, 1, 1), (frame, 1, 1, 1)]
        row = cache.measure(frame, "lossless", 2)
        self.assertTrue(row["exact_veto"])
        self.assertTrue(row["size_kill"])
        self.assertFalse(row["time_kill"])
        changed[0, 0, 3] = 0
        codec.side_effect = [(changed, 1, 1, 1)]
        with self.assertRaisesRegex(ValueError, "alpha"):
            cache.measure(frame, "3bpp", 1)

    @patch("jpegxs_cache.roundtrip")
    def test_decode_floor_can_rule_out_tenfold_even_when_one_reuse_wins(self, codec):
        _, frame = next(cache.scenes(64, 64))
        codec.return_value = (frame, 1, 2, 3)
        row = cache.measure(frame, "lossless", 1)
        self.assertTrue(row["free_fill_10x_ruled_out"])
        self.assertFalse(row["time_kill"])

    @patch("jpegxs_cache.roundtrip")
    def test_batch_charges_all_frames_and_catches_late_drift(self, codec):
        frames = cache.np.stack([frame for _, frame in cache.scenes(64, 64)])
        changed = frames.copy()
        changed[-1, -1, -1, 0] ^= 1
        codec.return_value = (changed, 1, 25, 25)
        row = cache.measure(frames, "lossless", 1)
        self.assertTrue(row["exact_veto"])
        self.assertFalse(row["time_kill"])
