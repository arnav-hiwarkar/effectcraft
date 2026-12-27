"""Original synthetic counter and packet records for the file-backed census."""
import json
from fractions import Fraction
import unittest
from unittest.mock import patch

from seek import CASES, counters, demand, suffix, timeline


class DecoderWork(unittest.TestCase):
    def test_same_instant_is_not_two_distinct_reads(self):
        self.assertEqual(demand(("3+3:10", "5+90:20")), (30, 50))

    def test_useful_dual_reads_are_not_redundant_work(self):
        header = "output,pictures,packets,seeks,hits,misses,evictions,pictures_per_output,packets_per_output,wall_seconds\n"
        record = "120,240,246,2,0,240,1,2.000000,2.050000,3.25"
        row = counters(header + record, CASES["dual"])
        self.assertEqual(row["pictures_per_position"], 1)
        self.assertGreater(row["packets_per_position"], row["pictures_per_position"])
        for broken in (record.replace("120,", "119,"), record.replace("2.050000", "2.000000"),
                       record.replace("3.25", "nan"), record + "\n" + record):
            with self.assertRaises(ValueError):
                counters(header + broken, CASES["dual"])

    def test_one_preroll_is_not_repeated_and_negative_deltas_are_unknown(self):
        short = dict(positions=30, pictures=210, packets=220)
        long = dict(positions=120, pictures=300, packets=310)
        self.assertEqual(suffix(short, long)["pictures_per_added_position"], 1)
        self.assertIsNone(suffix(short, dict(long, packets=200))["packets_per_added_position"])

    def test_presentation_order_and_fractional_cadence_are_required(self):
        packets = [dict(pts=i * 1001, duration=1001, flags="K" if i == 0 else "_") for i in (0, 2, 1)]
        stream = dict(time_base="1/30000", avg_frame_rate="30000/1001")

        def probe():
            data = json.dumps(dict(streams=[stream], packets=packets))
            with patch("seek.subprocess.check_output", return_value=data):
                return timeline("synthetic", 3)

        self.assertEqual(probe()[1:], (Fraction(30000, 1001), [0]))
        packets[2]["pts"] = 2002
        with self.assertRaises(ValueError):
            probe()


if __name__ == "__main__":
    unittest.main()
