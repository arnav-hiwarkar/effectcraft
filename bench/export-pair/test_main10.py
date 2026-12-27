"""Independent conversion controls for the offline Main10 diagnostic."""
import tempfile
import unittest
from pathlib import Path

import numpy as np

from main10 import planes, reference, score


class Main10(unittest.TestCase):
    def test_limited_endpoints_and_neutral_chroma(self):
        rgb = np.zeros((1, 2, 2, 3))
        rgb[:, 1] = 1
        y, cb, cr = planes(rgb)
        self.assertEqual(y.tolist(), [[[64, 64], [940, 940]]])
        self.assertEqual((cb.item(), cr.item()), (512, 512))
        rgb[:, 0, :, 0] = 1
        y, cb, cr = planes(rgb)
        self.assertEqual((y[0, 0, 0], cb.item(), cr.item()), (250, 461, 736))

    def test_transparent_pixels_and_half_red_use_the_blue_backdrop(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "float"
            rgba = np.zeros((2, 2, 4), dtype="<f4")
            rgba[0, 0] = [0.5, 0, 0, 0.5]
            rgba[1, 1] = [1, 0, 0, 1]
            path.write_bytes(np.array([0, 0, 1], dtype="<f4").tobytes() + rgba.tobytes() + bytes(16))
            deep, old, info = reference(path, 2, 2, 1)
            self.assertEqual(info["nonopaque"], 3)
            self.assertEqual(deep[0].tolist(), [[[189, 127], [127, 250]]])
            self.assertGreater(score(old, deep)["Y"]["max_error_codes"], 0)
            self.assertEqual(score(deep, deep)["Y"]["psnr_db"], "lossless")


if __name__ == "__main__":
    unittest.main()
