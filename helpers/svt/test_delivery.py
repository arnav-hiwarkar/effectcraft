"""Synthetic AV1 trace fragments for the delivery gate. No external programs."""

import unittest

from delivery import compare, svt_config, verify_trace


def trace(*fields):
    for name, value in fields:
        yield f"[trace_headers] 42 {name}    {value:b} = {value}\n"


SEQUENCE = ("enable_superres", 1)
HIDDEN = ("show_existing_frame", 0), ("show_frame", 0)
SHOWN = ("show_existing_frame", 0), ("show_frame", 1)
SCALE = ("use_superres", 1), ("coded_denom", 3)


class Delivery(unittest.TestCase):
    def test_reject_encoder_fallback_and_rate_drift(self):
        log = ("SVT-AV1 Encoder Lib v4.0.0\n"
               "preset / tune / pred struct  : 8 / PSNR / random access\n"
               "BRC mode / target bitrate (kbps)  : VBR / 6000\n")
        self.assertEqual(svt_config(log, 6000)["tune"], "PSNR")
        self.assertEqual(svt_config(log, 6000, "v4.0.0")["sdk"], "v4.0.0")
        with self.assertRaisesRegex(ValueError, "expected SVT SDK v4.0.1, observed v4.0.0"):
            svt_config(log, 6000, "v4.0.1")
        for changed in (log + log, log.replace("random access", "low delay"), log.replace("6000", "600")):
            with self.assertRaises(ValueError):
                svt_config(changed, 6000)

    def test_hidden_references_count_as_coded_only(self):
        fields = (SEQUENCE, *SHOWN, *SCALE, *HIDDEN, *SCALE, *SHOWN, *SCALE, ("show_existing_frame", 1))
        self.assertEqual(verify_trace(trace(*fields), 12, 3), 3)
        with self.assertRaises(ValueError):
            verify_trace(trace(*fields), 12, 4)

    def test_each_picture_must_supply_its_own_denominator(self):
        for fields in (
            (*SHOWN, *SCALE, *HIDDEN, ("use_superres", 1), ("coded_denom", 2)),
            (*SHOWN, *SCALE, *SCALE, *HIDDEN),
            (*SHOWN, *SCALE, *HIDDEN, ("use_superres", 0)),
            (*SHOWN, *SCALE, *HIDDEN, ("use_superres", 1)),
        ):
            with self.assertRaises(ValueError):
                verify_trace(trace(SEQUENCE, *fields), 12, 1)

    def test_control_has_no_scaling(self):
        self.assertEqual(verify_trace(trace(("enable_superres", 0), *SHOWN), 8, 1), 1)
        with self.assertRaises(ValueError):
            verify_trace(trace(SEQUENCE, *SHOWN, *SCALE), 8, 1)

    def test_speed_alone_cannot_earn_review(self):
        baseline = dict(render_encode_mux_ns=100, video_bytes=1000, vmaf=95)
        for wall, size, score in [(9, 1000, None), (9, 1000, 92.9), (9, 949, 95), (9, 1051, 95), (100, 1000, 95)]:
            row = dict(render_encode_mux_ns=wall, video_bytes=size, vmaf=score)
            compare(baseline, row)
            self.assertEqual(row["status"], "hold")
        row = dict(render_encode_mux_ns=90, video_bytes=1050, vmaf=93)
        compare(baseline, row)
        self.assertEqual(row["status"], "review")


if __name__ == "__main__":
    unittest.main()
