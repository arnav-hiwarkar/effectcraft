"""Regression checks for the paired seek_census reader."""
import json
import unittest
from unittest.mock import patch

import seek


class SeekTest(unittest.TestCase):
    def test_generated_zero_demand_cannot_pass_as_a_file_backed_run(self):
        raw = ("output,pictures,packets,seeks,hits,misses,evictions,wall_seconds,scene,mode\n"
               "48,0,0,0,0,0,0,0.2,alpha,generated\n")
        spans = seek.SCENE_CASES["alpha-control"]
        row = seek.counters(raw, spans, "alpha", True)
        self.assertEqual(row["pictures_per_output"], 0)
        self.assertIsNone(row["pictures_per_position"])
        with self.assertRaises(ValueError):
            seek.counters(raw, spans, "odd", True)
        with self.assertRaises(ValueError):
            seek.counters(raw.replace("generated", "overlay"), spans, "alpha")
        with self.assertRaises(ValueError):
            seek.counters(raw.replace("48,0", "48,1"), spans, "alpha", True)

    def test_trim_cost_and_two_positions_do_not_imply_a_seek_storm(self):
        for positions in [1, 2]:
            short = dict(requested_positions=12 * positions, pictures=190, packets=192, seeks=2)
            long = dict(requested_positions=48 * positions, pictures=190 + 36 * positions,
                        packets=192 + 36 * positions, seeks=2)
            long.update(seek.marginal(short, long))
            self.assertGreater(long["pictures"] / 48, 4)
            self.assertEqual(seek.decision([dict(head=long)] * 2)["verdict"], "kill_repeated_picture_work")
            self.assertEqual(seek.regime(dict(long, seeks_per_added_position=1)), "near_unit_pictures_only")

    def test_closure_needs_repeatable_restart_excess_and_lower_absolute_work(self):
        short = dict(requested_positions=12, pictures=180, packets=181, seeks=1)

        def trial(pictures, seeks):
            row = dict(requested_positions=48, pictures=pictures, packets=pictures + 1, seeks=seeks)
            return dict(row, **seek.marginal(short, row))

        storm, clean = trial(540, 32), trial(216, 1)
        pair = dict(base=storm, head=clean)
        self.assertEqual(seek.decision([pair, pair])["verdict"], "seek_storm_closed")
        self.assertEqual(seek.decision([dict(base=storm, head=storm)] * 2)["verdict"], "seek_storm_persists")
        self.assertEqual(seek.decision([pair])["verdict"], "inconclusive")
        self.assertEqual(seek.decision([pair, dict(base=storm, head=storm)])["verdict"], "inconclusive")
        self.assertEqual(seek.regime(trial(540, 1)), "excess_without_frequent_seeks")
        self.assertEqual(seek.regime(trial(170, 1)), "inconclusive")
        # A different cold preroll can cancel the entire incremental saving.
        self.assertNotEqual(seek.decision([dict(base=storm, head=dict(clean, pictures=600))] * 2)["verdict"],
                            "seek_storm_closed")

    def test_changed_prefix_and_invisible_source_invalidate_scene_comparisons(self):
        with self.assertRaises(ValueError):
            seek.check_overlay(["a", "b", "c"], ["a", "x"], ["x", "y", "z"])
        with self.assertRaises(ValueError):
            seek.check_overlay(["a", "b", "c"], ["a", "b"], ["a", "b", "c"])

    def test_long_gop_work_compares_against_both_cold_prefixes(self):
        left = dict(requested_positions=24, pictures=594, packets=596)
        right = dict(requested_positions=24, pictures=594, packets=598)
        split = dict(requested_positions=48, pictures=1188, packets=1194)
        estimate = seek.relative_work(split, left, right)
        self.assertEqual(estimate["pictures_vs_separate"], 1)
        self.assertEqual(estimate["packets_vs_separate"], 1)
        repeated = seek.relative_work(dict(split, pictures=28064), left, right)
        self.assertGreater(repeated["pictures_vs_separate"], 20)
        for invalid in (dict(left, requested_positions=12), dict(left, packets=0)):
            with self.assertRaises(ValueError):
                seek.relative_work(split, invalid, right)

    def test_fixed_preroll_cancels_for_single_and_dual_reads(self):
        for positions in (1, 2):
            short = dict(requested_positions=30 * positions, pictures=180 + 30 * positions, packets=190 + 30 * positions)
            long = dict(requested_positions=120 * positions, pictures=180 + 120 * positions, packets=190 + 120 * positions)
            estimate = seek.marginal(short, long)
            self.assertEqual(estimate["pictures_per_added_position"], 1)
            self.assertEqual(estimate["packets_per_added_position"], 1)
            self.assertIsNone(seek.marginal(short, dict(long, packets=1))["packets_per_added_position"])
            with self.assertRaises(ValueError):
                seek.marginal(long, short)

    def test_duplicate_source_positions_are_one_request(self):
        raw = "output,pictures,packets,seeks,hits,misses,evictions,wall_seconds\n30,30,32,1,0,1,0,0.2\n"
        row = seek.counters(raw, ["180+180:30"])
        self.assertEqual(row["pictures_per_position"], row["pictures_per_output"])
        self.assertEqual(row["packets_per_position"], row["packets_per_output"])

    def test_count_distant_positions_without_crediting_preroll_as_demand(self):
        raw = "output,pictures,packets,seeks,hits,misses,evictions,wall_seconds\n120,360,400,2,0,2,0,1.1\n"
        split = seek.counters(raw, seek.CASES["simultaneous"])
        trim = seek.counters(raw, seek.CASES["trimmed"])
        self.assertEqual(split["pictures_per_output"], trim["pictures_per_output"])
        self.assertEqual(split["pictures_per_position"] * 2, trim["pictures_per_position"])
        self.assertGreater(split["packets_per_output"], split["pictures_per_output"])
        for changed in (raw.replace("120,", "119,"), raw.replace("360,", "0,"), raw.replace("1.1", "nan")):
            with self.assertRaises(ValueError):
                seek.counters(changed, seek.CASES["linear"])

    def test_presentation_order_can_differ_from_packet_order_but_cannot_skip_a_tick(self):
        def probe(timestamps):
            data = dict(streams=[dict(avg_frame_rate="30000/1001", time_base="1/30000")],
                        packets=[dict(pts=t, flags="K" if t == 0 else "") for t in timestamps])
            with patch("seek.subprocess.check_output", return_value=json.dumps(data)):
                return seek.probe("movie.mp4")

        _, times, sync = probe([0, 2002, 1001])
        self.assertLess(times[1], times[2])
        self.assertEqual(sync, [0])
        for invalid in ([0, 2002, 1000], [0, 1001, 1001]):
            with self.assertRaises(ValueError):
                probe(invalid)


class SeekTiming(unittest.TestCase):
    def rows(self):
        rows = []
        for order in [("base", "head"), ("head", "base")] * 5:
            base = dict(output=24, requested_positions=48, pictures=28000, packets=28004,
                        process_ns=11_000_000_000, wall_seconds=10, decode_ns=9_500_000_000)
            head = dict(base, pictures=1200, packets=1204, process_ns=1_000_000_000,
                        wall_seconds=.8, decode_ns=100_000_000)
            rows.append({arm: base if arm == "base" else head for arm in order})
        return rows

    def test_decoder_work_is_not_a_process_speedup(self):
        rows = self.rows()
        self.assertTrue(seek.abba(rows)["tenfold_both_clocks_and_orders"])
        for pair in rows:
            pair["head"]["process_ns"] *= 2
        result = seek.abba(rows)
        self.assertGreater(result["base_over_head"]["pictures"]["median"], 10)
        self.assertFalse(result["tenfold_both_clocks_and_orders"])

    def test_order_effect_and_partial_blocks_do_not_count(self):
        rows = self.rows()
        for pair in rows[1::2]:
            pair["base"]["process_ns"] = 9_500_000_000
        result = seek.abba(rows)
        self.assertGreater(result["base_over_head"]["process_ns"]["median"], 10)
        self.assertFalse(result["tenfold_both_clocks_and_orders"])
        for invalid in (rows[:-1], rows[::-1]):
            with self.assertRaises(ValueError):
                seek.abba(invalid)

    def test_missing_or_overlapping_decoder_clock_has_no_ceiling(self):
        rows = self.rows()
        self.assertLess(seek.decode_ceiling(rows, "head"), seek.decode_ceiling(rows, "base"))
        del rows[0]["head"]["decode_ns"]
        rows[0]["base"]["decode_ns"] = rows[0]["base"]["process_ns"]
        for arm in ("base", "head"):
            self.assertIsNone(seek.decode_ceiling(rows, arm))
