"""Synthetic inputs for the offline HEVC splice probe."""

from fractions import Fraction
from io import BytesIO
import unittest

from x265_splice import compare, pack_holds, timescale, verify_clock


class SpliceTest(unittest.TestCase):
    def test_chroma_change_and_repeat_across_cut(self):
        # A 2x2 Main10 picture, differing only in one low bit of Cr.
        a = bytes(12)
        b = a[:10] + bytes([1, 0])
        source = BytesIO(a + a + b + a + a + a)
        packed = BytesIO()
        first = pack_holds(source, packed, 4, len(a))
        last = pack_holds(source, packed, 2, len(a))
        self.assertEqual(first, [2, 1, 1])
        self.assertEqual(last, [2])
        self.assertEqual(packed.getvalue(), a + b + a + a)
        schedule = timescale(Fraction(30000, 1001), first + last)
        self.assertEqual(schedule.splitlines()[1:], ["0 15000/1001", "1 30000/1001",
                                                     "3 15000/1001"])
        with self.assertRaises(ValueError):
            pack_holds(BytesIO(b[:-1]), BytesIO(), 1, len(a))

    def test_fractional_rate_and_partial_final_hold(self):
        fps = Fraction(30000, 1001)
        durations = [1, 3, 2]
        packets = [dict(pts=i * 3003, dts=i * 3003, duration=d * 3003, flags=flags)
                   for i, d, flags in [(0, 1, "K_"), (1, 3, "__"), (4, 2, "K_")]]
        info = {"streams": [dict(time_base="1/90000", duration_ts=6 * 3003)],
                "packets": packets}
        verify_clock(info, fps, 6, 4, durations)
        for index, field, bad in [(0, "pts", 1), (1, "dts", 3002), (2, "flags", "__"),
                                  (2, "duration", 3003)]:
            altered = [dict(p) for p in packets]
            altered[index][field] = bad
            with self.subTest(field=field), self.assertRaises(ValueError):
                verify_clock(dict(info, packets=altered), fps, 6, 4, durations)
        with self.assertRaises(ValueError):
            verify_clock(info, fps, 6, 3, durations)
        with self.assertRaises(ValueError):
            verify_clock(dict(info, packets=packets[:-1]), fps, 6, 4, durations)

    def test_time_win_cannot_hide_plane_loss_or_a_one_frame_dip(self):
        base = dict(wall_ns=1000, bytes=1200, elementary_bytes=1000, pictures=16,
                    vmaf=[95] * 16, mean_vmaf=95, psnr_yuv=[42, 42, "inf"])
        fast = dict(base, wall_ns=50, pictures=1)
        self.assertFalse(compare(base, fast)["reject"])
        for change in [dict(elementary_bytes=1021), dict(bytes=1225),
                       dict(psnr_yuv=[42, 41.8, "inf"]), dict(psnr_yuv=[42, 42, 80]),
                       dict(vmaf=[93.5] + [95] * 15, mean_vmaf=95 - 1.5 / 16)]:
            with self.subTest(change=change):
                self.assertTrue(compare(base, dict(fast, **change))["reject"])


if __name__ == "__main__":
    unittest.main()
