import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from av1_linux import device_index, jobs, measure, scenes, verdict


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
                measure(type("Job", (), dict(targets=[100], frames=1)), {}, None, Path(td), None)
