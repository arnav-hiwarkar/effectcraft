"""Generated SVT paired-run controls without external binaries."""
from argparse import Namespace
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import svt_tune as svt


class TuneScreen(unittest.TestCase):
    def test_metric_gain_cannot_hide_a_regression_or_slow_tail(self):
        rows = {name: dict(bd_pct=-7, worst_speed=1.01)
                for name in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct")}
        self.assertEqual(svt.verdict(rows)[0], "review")
        rows["V"]["worst_speed"] = .99
        self.assertEqual(svt.verdict(rows)[0], "hold")
        rows["V"]["bd_pct"] = .01
        self.assertEqual(svt.verdict(rows), ("kill", ["V"]))

    def test_paired_runner_uses_actual_payload_and_rejects_unstable_repeats(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ref = root / "raw"
            ref.write_bytes(bytes(6))
            args = Namespace(size=[2, 2], frames=1, reference=ref, base=ref, head=ref,
                             reducer=ref, candidate="library-svt10-vmaf", rates=[100, 200, 300, 400])
            unstable = False

            def encode(cmd):
                head = "lp=1:tune=5" in cmd
                mode = "10 / VMAF" if head else "8 / VQ"
                cmd[-1].write_bytes(b"changed" if unstable and cmd[-1].with_name("first-head.mp4").exists()
                                    else b"movie")
                return b"", ("(libsvtav1)\nSVT [version]: SVT-AV1 Encoder Lib v4.2.0\n"
                             f"preset / tune / pred struct : {mode} / random access\n")

            output = "\n".join(f"{name} 30 40 -6 0 1.3 1.1" for name in
                               ("Y", "U", "V", "VMAF", "VMAF-worst-5pct"))
            with (patch.object(svt.shutil, "which", return_value=str(ref)),
                  patch.object(svt, "run", side_effect=encode),
                  patch.object(svt, "score", return_value=dict(video_bytes=91, quality=[35]*5)),
                  patch.object(svt.subprocess, "check_output", return_value=output) as reduce):
                report = {}
                svt.paired(args, root, report)
                self.assertEqual(report["status"], "review")
                lines = reduce.call_args.kwargs["input"].splitlines()
                self.assertEqual(len(lines), 2 * len(args.rates))
                self.assertTrue(all(line.split()[2] == "91" for line in lines))
                unstable = True
                with self.assertRaisesRegex(ValueError, "unstable"):
                    svt.paired(args, root, {})
