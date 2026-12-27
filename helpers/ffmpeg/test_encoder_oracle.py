"""Generated timing and effective recipe controls. No codec installation needed."""
from argparse import Namespace
import unittest

from encoder_oracle import cut_plan, validate, verify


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

    def test_multi_shot_map_must_match_the_actual_decode(self):
        opts = Namespace(width=128, height=72, frames=7, fps=2)
        stream = dict(codec_name="av1", width=128, height=72, pix_fmt="yuv420p", time_base="1/2")
        frames = [dict(pts=i, duration=1, key_frame=int(i in (0, 3, 6))) for i in range(7)]
        info = dict(streams=[stream], frames=frames)
        verify(opts, info, "av1", [3, 6])
        with self.assertRaises(ValueError):
            verify(opts, info, "av1", [2, 6])
        for cuts in ([], [1, 4], [3, 3], [3, 7], [5]):
            with self.assertRaises(ValueError):
                cut_plan(cuts, 7, 2)

    def test_priority_warning_does_not_mask_preset_or_tune_override(self):
        opts = Namespace(recipe="library-svt10")
        log = ("(libsvtav1)\npreset / tune / pred struct : 10 / VQ / random access\n"
               "Svt[warn]: Failed to set thread priority\n")
        validate(opts, b"", log, 500, "candidate")
        for wrong in [log.replace("VQ", "PSNR"), log.replace("10", "8"),
                      log.replace("random access", "low delay"), log + "Failed to set tune"]:
            with self.subTest(log=wrong), self.assertRaises(ValueError):
                validate(opts, b"", wrong, 500, "candidate")

    def test_direct_helper_receipt_must_be_cold_and_match_the_pin(self):
        opts = Namespace(recipe="pipe-svt10", fps=30, cuts=[], helper_sha256="ab" * 32, width=320, height=180, frames=30)
        receipt = f"svt-av1@sha256:{opts.helper_sha256} k500 320x180 b8 frames=30 reused=0"
        log = "prediction=low-delay rate_mode=cbr cuts=-"
        validate(opts, receipt.encode(), log, 500, "candidate")
        for invalid in ("", log.replace("cbr", "vbr"), log.replace("low-delay", "random-access"), log.replace("=-", "=7")):
            with self.assertRaises(ValueError):
                validate(opts, receipt.encode(), invalid, 500, "candidate")
        for wrong in (receipt.replace("reused=0", "reused=30"), receipt.replace("ab", "ba"),
                      receipt.replace("k500", "k501"), receipt.replace("svt-av1", "aom-av1-good6")):
            with self.subTest(receipt=wrong), self.assertRaises(ValueError):
                validate(opts, wrong.encode(), log, 500, "candidate")

    def test_svt_tune_needs_matching_build_and_effective_mode(self):
        opts = Namespace(recipe="library-svt8-vmaf")
        log = ("(libsvtav1)\nSVT [version]: SVT-AV1 Encoder Lib v4.2.0\n"
               "preset / tune / pred struct : 8 / VMAF / random access\n")
        self.assertIn("4.2.0", validate(opts, b"", log, 500, "candidate"))
        for wrong in (log.replace("VMAF", "5"), log.replace("VMAF", "VQ"),
                      log.replace("4.2", "4.1"), log.replace("AV1", "AV1-HDR"), log + log):
            with self.subTest(log=wrong), self.assertRaises(ValueError):
                validate(opts, b"", wrong, 500, "candidate")
        for fork in ("hdr", "psyex"):
            opts.recipe = f"library-svt8-{fork}"
            vq = log.replace("VMAF", "VQ")
            with self.assertRaises(ValueError):
                validate(opts, b"", vq, 500, "candidate")
            validate(opts, b"", vq.replace("AV1", "AV1-" + fork.upper()), 500, "candidate")
