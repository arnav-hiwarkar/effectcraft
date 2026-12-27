import unittest

import amf_av1 as trial


class Depth(unittest.TestCase):
    def test_no_implicit_downconvert(self):
        with self.assertRaisesRegex(ValueError, "NV12"):
            trial.amf_options(True, True, 10)

    def test_reject_8bit_and_reexpanded_8bit(self):
        stream = dict(codec_name="av1", width=trial.W, height=trial.H, time_base="1/30",
                      avg_frame_rate="30/1", pix_fmt="yuv420p10le")
        packets = [dict(pts=i, size=42, duration=1, flags="K" if not i else "")
                   for i in range(trial.N)]
        info = dict(streams=[stream], packets=packets)
        y = trial.sentinel()
        trial.verify_depth(info, y.tobytes())
        for bad in (y >> 2 << 2, y[::-1], y[:-1]):
            with self.assertRaises(ValueError):
                trial.verify_depth(info, bad.tobytes())
        stream["pix_fmt"] = "yuv420p"
        with self.assertRaisesRegex(ValueError, "native"):
            trial.verify_depth(info, y.tobytes())
