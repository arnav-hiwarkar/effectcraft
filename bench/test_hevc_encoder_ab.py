import unittest

from hevc_encoder_ab import bd_rate, summarize


def rows(arm, scale, cpu, sha="a"):
    return [dict(clip="c", qp=qp, arm=arm, rep=0, cpu_s=cpu, wall_s=1.0, sha256=sha, bytes=int(scale * 2 ** (10 - i)), psnr=[50.0 - 3 * i] * 3)
            for i, qp in enumerate((18, 24, 30, 36))]


class HevcEncoderAb(unittest.TestCase):
    def test_a_stream_a_tenth_larger_at_equal_quality_costs_a_tenth(self):
        base = [(1000 * 2**i, 30.0 + 3 * i) for i in range(5)]
        self.assertAlmostEqual(bd_rate(base, [(r * 1.1, q) for r, q in base]), 10, places=6)

    def test_a_coarser_setting_on_the_same_curve_is_free(self):
        base = [(1000 * 2**i, 30.0 + 3 * i) for i in range(6)]
        self.assertAlmostEqual(bd_rate(base[1:], base[:5]), 0, places=6)

    def test_curves_that_cannot_be_compared_have_no_rate(self):
        curve = [(1000 * 2**i, 30.0 + 3 * i) for i in range(4)]
        self.assertIsNone(bd_rate(curve, curve[:3]))
        self.assertIsNone(bd_rate(curve, [(r, 40.0 - q) for r, q in curve]))
        self.assertIsNone(bd_rate(curve, [(r, q + 100) for r, q in curve]))
        self.assertIsNone(bd_rate(curve, [(r, None) for r, _ in curve]))

    def test_speed_is_baseline_over_candidate(self):
        clip, = summarize(rows("old", 100, 4.0) + rows("new", 101, 2.0), "old", "new")
        self.assertAlmostEqual(clip["cpu"], 2)
        self.assertGreater(clip["bd"][0], 0)
        self.assertEqual(clip["same"], 4)

    def test_an_encoder_that_changes_its_mind_is_refused(self):
        again = [dict(r, rep=1, sha256="b") for r in rows("new", 100, 2.0)]
        old = rows("old", 100, 4.0)
        with self.assertRaises(ValueError):
            summarize(old + [dict(r, rep=1) for r in old] + rows("new", 100, 2.0) + again, "old", "new")


if __name__ == "__main__":
    unittest.main()
