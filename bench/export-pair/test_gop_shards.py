import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import gop_shards as gop


def receipt(lanes=2, shards="false"):
    return dict(video={}, sync_frames=[0, 60], frames_sha256=list(range(73)), file_sha256="b",
                gop_open=[f"gop_open lanes={lanes} shards={shards} fresh=true"])


class Shards(unittest.TestCase):
    def test_isolation_and_order(self):
        flags = []

        def measure(exe, case, root, threads, overrides):
            self.assertEqual(case[1], "hevc-cq")
            flags.append((gop.run.job_env(threads) | overrides).get(gop.FLAG))
            return receipt(shards="true" if flags[-1] == "1" else "false")

        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, {gop.FLAG: "1"}):
            with patch.object(gop.run, "measure", measure):
                gop.collect(Path(__file__), Path(root) / "rows")
        self.assertEqual(flags, [None, "0", "1", "1", "0", None])

    def test_off_drift(self):
        row = receipt()
        with tempfile.TemporaryDirectory() as root:
            with patch.object(gop.run, "measure", side_effect=[row, dict(row, file_sha256="c")]):
                with self.assertRaisesRegex(ValueError, "shards=0 changed file_sha256"):
                    gop.collect(Path(__file__), Path(root) / "rows")

    def test_frozen_reference_tail(self):
        row = dict(receipt(), frames_sha256=list(range(60)) + [59] * 13)
        with tempfile.TemporaryDirectory() as root, patch.object(gop.run, "measure", return_value=row):
            with self.assertRaisesRegex(ValueError, "frozen GOP tail"):
                gop.collect(Path(__file__), Path(root) / "rows")

    def test_reject_unproven_admission(self):
        for control, rows in [
            (False, [dict(receipt(), gop_open=[])]),
            (False, [receipt(), receipt(), receipt()]),
            (True, [receipt(1), receipt(1), receipt(shards="true")]),
        ]:
            with self.subTest(rows=rows), tempfile.TemporaryDirectory() as root:
                with patch.object(gop.run, "measure", side_effect=rows):
                    with self.assertRaisesRegex(ValueError, "expected gop_open"):
                        gop.collect(Path(__file__), Path(root) / "rows", control)

    def test_serial_control(self):
        with tempfile.TemporaryDirectory() as root, patch.object(gop.run, "measure", return_value=receipt(1)) as measure:
            gop.collect(Path(__file__), Path(root) / "rows", control=True)
            self.assertEqual([call.args[1][1] for call in measure.call_args_list], ["hevc"] * 6)

    def test_missing_gop_boundary(self):
        with tempfile.TemporaryDirectory() as root, patch.object(gop.run, "measure", return_value=dict(receipt(), sync_frames=[0])):
            with self.assertRaisesRegex(ValueError, "unexpected sync frames"):
                gop.collect(Path(__file__), Path(root) / "rows")
