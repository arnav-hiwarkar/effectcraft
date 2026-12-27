import ctypes as c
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


class DecoderTests(unittest.TestCase):
    def test_geometry_disagreement_falls_back_before_device_allocation(self):
        cuda, jpeg = Mock(), Mock()
        for call in (jpeg.nvjpegCreateEx, jpeg.nvjpegJpegStateCreate,
                     jpeg.nvjpegJpegStreamCreate, jpeg.nvjpegDecodeBatchedInitialize,
                     jpeg.nvjpegJpegStreamParseHeader):
            call.return_value = 0

        def supported(handle, stream, result):
            c.cast(result, c.POINTER(c.c_int))[0] = 0
            return 0

        def geometry(stream, width, height):
            c.cast(width, c.POINTER(c.c_uint))[0] = 1920
            c.cast(height, c.POINTER(c.c_uint))[0] = 1080
            return 0

        jpeg.nvjpegDecodeBatchedSupported.side_effect = supported
        jpeg.nvjpegJpegStreamGetFrameDimensions.side_effect = geometry
        with patch("ctypes.CDLL", side_effect=[cuda, jpeg]):
            decoder = nvjpeg.Decoder()
        self.assertIsNone(decoder.decode(b"compressed", 1080, 1920))
        cuda.cudaMalloc.assert_not_called()
        jpeg.nvjpegDecodeBatched.assert_not_called()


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
