import unittest

from linker_economics import dirty_model, groups, key, screen, summarize


class LinkerEconomicsTest(unittest.TestCase):
    def test_ripple_recovers_suffix_only_when_cut_resets_grid(self):
        before = bytes(range(100))
        after = before[:31] + b"abc" + before[31:]

        old = groups(len(before), [31], 20)
        revised = groups(len(after), [31, 34], 20)
        fixed = groups(len(before), [], 20)
        self.assertEqual(dirty_model(before, after, old, revised, 1)["dirty_frames"],
                         len(after) - len(before))
        self.assertGreater(dirty_model(before, after, fixed, revised, 1)["dirty_fraction"], .5)
        self.assertGreater(dirty_model(before, after, fixed, groups(len(after), [], 20), 1)
                           ["dirty_fraction"], .5)

    def test_scattered_changes_dirty_whole_groups_including_tail(self):
        before = bytes(range(41))
        after = bytearray(before)
        spans = groups(len(before), [23], 10)
        for a, b in spans:
            after[b - 1] ^= 1
        self.assertTrue(all(key(before, s, 1) != key(after, s, 1) for s in spans))

    def test_invalid_edges_never_form_empty_or_overlapping_units(self):
        for cuts in ([0], [10], [4, 4], [5, 3], [-1]):
            with self.assertRaises(ValueError):
                groups(10, cuts, 5)

    def test_kill_thresholds_are_independent_and_strict(self):
        self.assertFalse(screen(1.03, 1.02, .1))
        self.assertEqual(screen(1.031, 1.021, .101), ["size", "cold_time", "dirty_link"])

    def test_time_is_paired_and_one_decode_failure_vetoes_all(self):
        rows = [dict(cold_s=t, anchored_s=t, lookup_encode_s=.04*t, link_s=.05*t,
                     cold_bytes=100, anchored_bytes=99, linked_bytes=104, errors=[])
                for t in (1, 10, 100)]
        rows[0]["errors"] = ["occupancy_decode"]
        rows[0]["link_s"] = 10
        result = summarize(rows)
        self.assertAlmostEqual(result["dirty_link_ratio"], .09)
        self.assertEqual(result["kills"], ["size", "occupancy_decode"])
        self.assertEqual(result["verdict"], "default-off")

    def test_frame_fraction_cannot_stand_in_for_wall_time(self):
        row = dict(cold_s=10, anchored_s=10, lookup_encode_s=1.1, link_s=.2,
                   dirty_frames=1, cold_bytes=100, anchored_bytes=100, linked_bytes=100,
                   errors=[])
        result = summarize([row])
        self.assertGreater(result["zero_link_model_ratio"], .1)
        self.assertLess(result["link_only_ratio"], .1)
        self.assertEqual(result["kills"], ["dirty_link"])
