import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import gop_shards as gop


class Shards(unittest.TestCase):
    def test_isolation_and_order(self):
        flags = []

        def measure(exe, case, root, threads, overrides):
            self.assertEqual(case[1], "hevc-cq")
            flags.append((gop.run.job_env(threads) | overrides).get(gop.FLAG))
            return dict(video={}, frames_sha256=list(range(73)), file_sha256="b")

        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, {gop.FLAG: "1"}):
            with patch.object(gop.run, "measure", measure):
                gop.collect(Path(__file__), Path(root) / "rows")
        self.assertEqual(flags, [None, "0", "1", "1", "0", None])

    def test_off_drift(self):
        row = dict(video={}, frames_sha256=list(range(73)), file_sha256="b")
        with tempfile.TemporaryDirectory() as root:
            with patch.object(gop.run, "measure", side_effect=[row, dict(row, file_sha256="c")]):
                with self.assertRaisesRegex(ValueError, "shards=0 changed file_sha256"):
                    gop.collect(Path(__file__), Path(root) / "rows")

    def test_frozen_reference_tail(self):
        row = dict(video={}, frames_sha256=list(range(60)) + [59] * 13, file_sha256="b")
        with tempfile.TemporaryDirectory() as root, patch.object(gop.run, "measure", return_value=row):
            with self.assertRaisesRegex(ValueError, "frozen GOP tail"):
                gop.collect(Path(__file__), Path(root) / "rows")
