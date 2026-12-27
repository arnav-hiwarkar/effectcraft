"""Synthetic demuxer records for the join gate. No encoder binaries needed."""
from copy import deepcopy
import unittest

from check_joins import DEN, H, NUM, W, inspect


class JoinRecords(unittest.TestCase):
    def test_fractional_clock_and_sync_map_survive_timescale_conversion(self):
        config = "SHA256:" + "ab" * 32
        stream = dict(codec_name="hevc", width=W, height=H, pix_fmt="yuv420p10le",
                      color_range="tv", color_space="bt709", color_transfer="bt709",
                      color_primaries="bt709", extradata_hash=config, extradata_size=100,
                      time_base=f"1/{2 * NUM}", duration_ts=12 * DEN)
        packets = [dict(pts=i * 2 * DEN, dts=i * 2 * DEN, duration=2 * DEN,
                        flags="K__" if i in (0, 2) else "___", size="100",
                        data_hash="SHA256:" + f"{i:064x}") for i in range(6)]
        info = dict(streams=[stream], packets=packets)
        self.assertEqual(inspect(info, "ffmpeg-x265-10", [2, 4]), (config, [p["data_hash"] for p in packets]))
        for section, index, key, value in (
            ("packets", 2, "flags", "___"), ("packets", 3, "flags", "K__"),
            ("packets", 2, "dts", 0), ("packets", 2, "pts", 0),
            ("packets", 5, "duration", DEN), ("packets", 1, "data_hash", ""),
            ("streams", 0, "duration_ts", 12 * DEN - 1), ("streams", 0, "color_range", "pc"),
            ("streams", 0, "extradata_size", 0), ("streams", 0, "pix_fmt", "yuv420p"),
        ):
            changed = deepcopy(info)
            changed[section][index][key] = value
            with self.subTest(index=index, key=key), self.assertRaises(ValueError):
                inspect(changed, "ffmpeg-x265-10", [2, 4])
