import io
import unittest
from unittest.mock import Mock, patch

import nvjpeg
from report import report


class WorkerTests(unittest.TestCase):
    def run_worker(self, request, replies):
        decoder = Mock()
        decoder.decode.side_effect = replies
        output = io.BytesIO()
        with patch("signal.alarm"):
            nvjpeg.serve(decoder, io.BytesIO(request), output)
        return output.getvalue()

    def test_unsupported_does_not_desync_next_frame(self):
        frame = nvjpeg.HEADER.pack(3, 2, 1) + b"abc"
        self.assertEqual(self.run_worker(frame * 2, [None, b"abcdef"]),
                         b"\x00\x01abcdef")

    def test_bad_geometry_short_body_and_short_rgb(self):
        for size, w, h, error in [(1, 0, 1, ValueError),
                                  (1, 8192, 8192, ValueError),
                                  (2, 2, 1, EOFError),
                                  (1, 2, 1, ValueError)]:
            with self.subTest(w=w, h=h, size=size), self.assertRaises(error):
                self.run_worker(nvjpeg.HEADER.pack(size, w, h) + b"x", [b"rgb"])


class EvidenceTests(unittest.TestCase):
    def test_slow_cold_and_wrong_warm_cannot_pass(self):
        prefix = "nvjpeg cold={} width=1920 height=1080 hw_ns={} cpu_ns=20 same={}"
        lines = [prefix.format("true", 20, "true")] * 7
        lines += [prefix.format("false", 1, "true")] * 7
        lines.append(prefix.format("false", 1, "false"))
        cold, warm = report(lines)
        self.assertIn("KILL latency", cold)
        self.assertIn("KILL parity", warm)
        self.assertIn("UNMEASURED", next(report(["worker unavailable"])))


if __name__ == "__main__":
    unittest.main()
