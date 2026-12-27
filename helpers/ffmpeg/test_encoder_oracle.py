"""Generated timing and effective recipe controls. No codec installation needed."""
from argparse import Namespace
import unittest

from encoder_oracle import validate, verify


class EncoderOracle(unittest.TestCase):
    def test_reject_clock_duplicate_and_missing_second_key(self):
        opts = Namespace(width=128, height=72, frames=5, fps=2)
        stream = dict(codec_name="av1", width=128, height=72, pix_fmt="yuv420p", time_base="1/120")
        frames = [dict(pts=60*i, duration=60, key_frame=int(i % 4 == 0)) for i in range(5)]
        verify(opts, dict(streams=[stream], frames=frames), "av1")
        for index, change in [(2, dict(pts=60)), (4, dict(duration=59)), (4, dict(key_frame=0))]:
            changed = frames.copy()
            changed[index] = dict(frames[index], **change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                verify(opts, dict(streams=[stream], frames=changed), "av1")

    def test_priority_warning_does_not_mask_preset_or_tune_override(self):
        opts = Namespace(recipe="svt10")
        log = ("(libsvtav1)\npreset / tune / pred struct : 10 / VQ / random access\n"
               "Svt[warn]: Failed to set thread priority\n")
        validate(opts, b"", log, 500, "candidate")
        for wrong in [log.replace("VQ", "PSNR"), log.replace("10", "8"),
                      log.replace("random access", "low delay"), log + "Failed to set tune"]:
            with self.subTest(log=wrong), self.assertRaises(ValueError):
                validate(opts, b"", wrong, 500, "candidate")

    def test_direct_helper_receipt_must_be_cold_and_match_the_pin(self):
        opts = Namespace(recipe="pipe-svt10", helper_sha256="ab" * 32, width=320, height=180, frames=30)
        receipt = f"svt-av1@sha256:{opts.helper_sha256} k500 320x180 b8 frames=30 reused=0"
        validate(opts, receipt.encode(), "", 500, "candidate")
        for wrong in (receipt.replace("reused=0", "reused=30"), receipt.replace("ab", "ba"),
                      receipt.replace("k500", "k501"), receipt.replace("svt-av1", "aom-av1-good6")):
            with self.subTest(receipt=wrong), self.assertRaises(ValueError):
                validate(opts, wrong.encode(), "", 500, "candidate")
