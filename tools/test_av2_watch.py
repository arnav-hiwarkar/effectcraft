"""Negative controls for the offline AV2 screen. No encoder installation needed."""

import tempfile
import unittest
from pathlib import Path

import av2_watch as watch


class Av2Watch(unittest.TestCase):
    def test_partial_or_unsupported_pictures_never_enter_the_trial(self):
        # Original flat I420 input constructed in memory for framing tests.
        data = b"YUV4MPEG2 W64 H64 F30:1 Ip C420jpeg\n" + (b"FRAME\n" + bytes([128]) * 6144) * 4
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "input.y4m"
            path.write_bytes(data)
            geometry, first = watch.y4m(path)
            path.write_bytes(data[:-1] + b"\x7f")
            changed, second = watch.y4m(path)
            self.assertEqual(geometry, changed)
            self.assertNotEqual(first, second)
            for refused in (data[:-1], data.replace(b"W64", b"W63"), data.replace(b"C420jpeg", b"C420p10"),
                            data.replace(b"C420jpeg", b"C444alpha"), data.replace(b"Ip", b"It")):
                path.write_bytes(refused)
                with self.assertRaises(ValueError):
                    watch.y4m(path)

    def test_unreachable_or_reversed_quality_does_not_supply_a_speed_ratio(self):
        def trial(crf):
            return {"crf": crf, "vmaf": 100 - crf}

        match = watch.match(80.4, trial)
        self.assertLessEqual(abs(match["vmaf"] - 80.4), 0.5)
        with self.assertRaises(ValueError):
            watch.match(25, trial)
        with self.assertRaises(ValueError):
            watch.match(80, lambda crf: {"vmaf": 90 if crf < 32 else 95})

    def test_metric_coverage_requires_every_display_index_once(self):
        def frame(index, score):
            return {"frameNum": index, "metrics": {"vmaf": score}}

        first = frame(0, 90)
        for rows in ([first], [first, first], [first, frame(1, float("nan"))]):
            with self.assertRaises(ValueError):
                watch.vmaf({"frames": rows}, 2)


if __name__ == "__main__":
    unittest.main()
