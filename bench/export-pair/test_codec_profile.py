import unittest

from codec_profile import profile


class CodecProfile(unittest.TestCase):
    report = "640 360 18 2000 10 3 Some(9)"
    rows = """1.000 100.00 1.000 100.00 <Total>
0.650 65.00 0.850 85.00 <craft_video::av1::encode::decide::Decider>::try_tx
0.150 15.00 0.300 30.00 effectcraft_raster::warp::Warp
0.050 5.00 0.100 10.00 pulp::<effectcraft_raster::yuv::dispatch::planar>
0.150 15.00 0.200 20.00 libc""".splitlines()

    def test_separates_conversion_and_bounds_overlap(self):
        data = profile(self.report, self.rows)
        self.assertEqual(data["overlap_bounds_s"], [2, 3])
        self.assertEqual(data["exclusive_cpu_s"], dict(render=.15, encode=.65, convert=.05, other=.15))

    def test_rejects_truncation_mixed_profiles_and_parallel_sums(self):
        for rows in (self.rows[:-1], self.rows * 2, self.rows[1:]):
            with self.assertRaises(ValueError):
                profile(self.report, rows)
        with self.assertRaises(ValueError):
            profile(self.report.replace("Some(9)", "Some(11)"), self.rows)
