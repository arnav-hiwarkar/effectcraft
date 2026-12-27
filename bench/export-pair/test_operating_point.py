import unittest

from operating_point import at_quality, rate_exhausted, slice_qps, verdict


def row(size, *psnr, us=1000):
    return dict(bytes=size, us=us, psnr=dict(zip("yuv", psnr)))


LADDER = [row(100, 40, 42, 44, us=10), row(200, 44, 46, 48, us=20), row(400, 48, 50, 52, us=40), row(800, 52, 54, 56, us=80)]


class OperatingPoint(unittest.TestCase):
    def test_reads_one_qp_per_picture_from_either_codec(self):
        hevc = """[trace_headers @ 0x1] 27          init_qp_minus26                 1 = 0
[trace_headers @ 0x1] 16          first_slice_segment_in_pic_flag 1 = 1
[trace_headers @ 0x1] 40          slice_qp_delta                  000010001 = -8
[trace_headers @ 0x1] 16          first_slice_segment_in_pic_flag 0 = 0
[trace_headers @ 0x1] 40          slice_qp_delta                  1 = 0"""
        avc = """[trace_headers @ 0x1] 27          pic_init_qp_minus26             010 = 1
[trace_headers @ 0x1] 8           first_mb_in_slice               1 = 0
[trace_headers @ 0x1] 40          slice_qp_delta                  00110 = 3
[trace_headers @ 0x1] 8           first_mb_in_slice               00101 = 4
[trace_headers @ 0x1] 40          slice_qp_delta                  1 = 0"""
        self.assertEqual(slice_qps(hevc), [18])
        self.assertEqual(slice_qps(avc), [30])

    def test_a_flat_low_qp_with_budget_left_means_bitrate_no_longer_helps(self):
        held = [26, 23, 20] + [18] * 57
        self.assertTrue(rate_exhausted(held, 700_000, 30, 15_000))
        self.assertFalse(rate_exhausted(held, 700_000, 30, 3_000), "the budget was spent")
        self.assertFalse(rate_exhausted([18, 24, 30, 36] * 15, 700_000, 30, 15_000), "the QP is still moving")

    def test_the_worst_plane_decides(self):
        good = verdict(row(210, 44, 46, 48), LADDER)
        self.assertEqual(good["result"], "within")
        # Software reaches this luma with 200 bytes but this U plane with 100.
        poor = verdict(row(210, 44, 42, 48), LADDER)
        self.assertEqual(poor["result"], "over")
        self.assertAlmostEqual(poor["worst_byte_ratio"], 2.1)
        self.assertAlmostEqual(poor["planes"]["u"]["software_us"], 10)

    def test_never_extrapolates_or_accepts_a_reversed_ladder(self):
        self.assertEqual(verdict(row(900, 53, 50, 52), LADDER)["result"], "hold")
        with self.assertRaises(ValueError):
            at_quality([(40, LADDER[1]), (44, LADDER[0])], 42, "bytes")


if __name__ == "__main__":
    unittest.main()
