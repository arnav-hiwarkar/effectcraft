"""Regression checks for the paired seek_census reader."""
import json
import unittest
from unittest.mock import patch

import seek


class SeekTest(unittest.TestCase):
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
