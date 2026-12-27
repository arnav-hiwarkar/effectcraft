from argparse import Namespace
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from av1_linux import device_index, jobs, measure, scenes, source_hashes, verdict


class LinuxAv1(unittest.TestCase):
    def test_bind_by_render_device_not_enumeration_or_vendor(self):
        info = """GPU0:
    hasRender = true
    renderMajor = 226
    renderMinor = 129
GPU1:
    hasRender = true
    renderMajor = 226
    renderMinor = 128
"""
        self.assertEqual(device_index(info, 226, 128), 1)
        for bad in (info.replace("129", "128"), info.replace("true", "false"), ""):
            with self.assertRaises(ValueError):
                device_index(bad, 226, 128)

    def test_tail_or_rate_regression_kills_even_with_fast_mean(self):
        fast = dict(bd_pct=-2, worst_speed=1.1, mean_speed=10)
        self.assertEqual(verdict([fast]), "candidate")
        for regression in (dict(bd_pct=.01), dict(worst_speed=.99)):
            self.assertEqual(verdict([fast, fast | regression]), "kill")
        self.assertEqual(verdict([]), "inconclusive")
        self.assertEqual(verdict([fast | dict(worst_speed=1, mean_speed=1)]), "inconclusive")

    def test_reject_partial_corpus_reversed_quantizers_and_truncated_source(self):
        with tempfile.TemporaryDirectory() as td:
            plan = Path(td) / "plan.json"
            ref = Path(td) / "ref"
            ref.write_bytes(bytes(24))
            config = dict(codec="av1", size=[4, 4], frames=1, qindex=[200, 150, 100, 50],
                          scenes={n: dict(reference="ref") for n in scenes([4, 4])})
            plan.write_text(json.dumps(config))
            self.assertTrue(jobs(plan, "cqp"))
            for change in (dict(scenes={}), dict(qindex=[50, 100, 150, 200]), dict(frames=2)):
                plan.write_text(json.dumps(config | change))
                with self.assertRaises(ValueError):
                    jobs(plan, "cqp")

    def test_unstable_movie_never_reaches_scorer(self):
        def encode(api, device, job, target, movie, frames):
            movie.write_bytes(bytes(encode.calls))
            encode.calls += 1
            return 1
        encode.calls = 1
        with tempfile.TemporaryDirectory() as td, patch("av1_linux.encode", encode):
            with self.assertRaisesRegex(ValueError, "unstable vulkan"):
                measure(Namespace(targets=[100], frames=1), {}, None, Path(td), None)

    def test_copies_cannot_fill_out_a_corpus(self):
        with tempfile.TemporaryDirectory() as td:
            cohort = {}
            for scene in ("demo", "moving"):
                path = Path(td) / scene
                path.write_bytes(bytes(24))
                cohort[scene] = Namespace(reference=path)
            with self.assertRaisesRegex(ValueError, "duplicate"):
                source_hashes(cohort)

    def test_cqp_rank_uses_measured_payload_and_per_arm_median(self):
        job = Namespace(targets=[200, 150, 100, 50], frames=1)
        report = "".join(f"{name} 20 40 -1 0 1.2 1.1\n"
                         for name in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct"))

        def encode(api, device, job, target, movie, frames):
            movie.write_bytes(bytes([target]))
            return 15 if api == "vaapi" else 10

        def score(movie, *args):
            return dict(video_bytes=300 - movie.read_bytes()[0], quality=[30] * 5)

        with (tempfile.TemporaryDirectory() as td, patch("av1_linux.encode", encode),
              patch("av1_linux.score", score),
              patch("av1_linux.subprocess.check_output", return_value=report) as reduce):
            measure(job, {}, "reducer", Path(td), lambda **row: None)
            rows = [s.split() for s in reduce.call_args.kwargs["input"].splitlines()]
            for arm in (rows[::2], rows[1::2]):
                self.assertTrue(all(int(a[1]) < int(b[1]) and int(a[2]) < int(b[2])
                                    for a, b in zip(arm, arm[1:])))
            self.assertGreater(int(rows[0][3]), int(rows[1][3]))

    def test_changed_movie_never_reaches_the_rate_reducer(self):
        job = Namespace(targets=[100], frames=1)

        def encode(api, device, job, target, movie, frames):
            movie.write_bytes(b"original")
            return 100

        def score(movie, *args):
            movie.write_bytes(b"replaced")
            return dict(video_bytes=8, quality=[30] * 5)

        with (tempfile.TemporaryDirectory() as td, patch("av1_linux.encode", encode),
              patch("av1_linux.score", score), patch("av1_linux.subprocess.check_output") as reduce):
            with self.assertRaisesRegex(ValueError, "movie changed during scoring"):
                measure(job, {}, "reducer", Path(td), lambda **row: None)
            reduce.assert_not_called()
