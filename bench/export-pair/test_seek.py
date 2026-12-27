"""Regression checks for the paired seek_census reader."""
import json
import unittest
from unittest.mock import patch

import seek


class SeekTest(unittest.TestCase):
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
