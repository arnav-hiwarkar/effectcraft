"""Synthetic controls for the fork's four-arm benchmark, no CLI needed."""
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import ci_gate
from corpus import expected_plan
import four_binary as square
import hevc_quality as quality


def trial(scene, stock=200, patched=100):
    plan = square.hevc_plan(expected_plan(scene))
    keys = {arm: str(i + 1) * 64 for i, arm in enumerate(square.ORDER)}
    checks = {key: dict(decoded="e"*64, pcm_sha256="b"*64, first_frame_luma_levels=700) for key in keys.values()}
    evidence = {key: dict(video_bytes=100) for key in checks}
    timing = dict(frames=plan["frames"], renderer="Software Rendering",
                  encoder="built-in software encoder (not a hardware encoder)")
    rows = [{arm: dict(ns=(patched if arm.endswith("-stack") else stock) * (100+i),
                       kib=80 if arm.endswith("-stack") else 100, bytes=120,
                       timing=timing, cache=0, digest=keys[arm]) for arm in order}
            for i, order in enumerate(square.SWEEPS)]
    return dict(plan=plan, checks=checks, quality=dict(outputs=evidence), rows=rows,
                sources={scene + ".ecproj": "a"*64, "scene.mp4": "b"*64, "photo.png": "c"*64})


class Square(unittest.TestCase):
    def test_direct_application_ratios_are_not_subject_to_the_codec_threshold(self):
        results = {s: square.evaluate(ci_gate, s, trial(s, 150)) for s in square.SCENES}
        verdict = square.reduce_square(results)
        self.assertEqual(verdict["status"], "PASS")
        self.assertAlmostEqual(verdict["contrasts"]["stock"]["geomean"], 1)
        self.assertAlmostEqual(verdict["contrasts"]["combined"]["geomean"], 1.5)
        self.assertAlmostEqual(verdict["contrasts"]["head-codec"]["rss"]["geomean"], 1.25)
        self.assertIn("Main10", square.summary(verdict, results))
        # One revision below the threshold kills even if the other wins.
        for s in square.SCENES:
            data = trial(s)
            for row in data["rows"]:
                row["head-stack"]["ns"] = row["head"]["ns"]
            results[s] = square.evaluate(ci_gate, s, data)
        self.assertEqual(square.reduce_square(results)["status"], "KILL")
        results.pop("odd")
        with self.assertRaises(ValueError):
            square.reduce_square(results)

    def test_wrong_plan_order_repeat_or_reuse_never_get_time_credit(self):
        for change in ("plan", "order", "duplicate", "reuse", "receipt"):
            data = trial("demo")
            if change == "plan":
                data["plan"]["fmt"] = "h264"
            elif change == "order":
                data["rows"][3] = data["rows"][0]
            elif change == "duplicate":
                data["rows"][2] = data["rows"][0]
            elif change == "reuse":
                data["rows"][0]["head"]["timing"]["reused_frames"] = 1
            else:
                data["checks"].popitem()
            with self.subTest(change=change), self.assertRaises(ValueError):
                square.evaluate(ci_gate, "demo", data)

    def test_codec_audio_payload_and_changed_reconstruction(self):
        for change in ("audio", "size", "plane", "equal"):
            data = trial("footage")
            key = data["rows"][0]["head-stack"]["digest"]
            outputs = data["quality"]["outputs"]
            if change == "audio":
                data["checks"][key]["pcm_sha256"] = "a"*64
            elif change == "size":
                outputs[key]["video_bytes"] = 106
            else:
                data["checks"][key]["decoded"] = "d"*64
                for arm in outputs.values():
                    arm["sse"] = {plane: [100]*60 for plane in "YUV"}
                if change == "plane":
                    outputs[key]["sse"]["V"][-1] = 115
                else:
                    self.assertFalse(square.evaluate(ci_gate, "footage", data)["head-codec"]["issues"])
                    continue
            with self.subTest(change=change), self.assertRaises(quality.QualityFailure):
                square.evaluate(ci_gate, "footage", data)

    def test_lossless_pooled_and_worst_frame_have_separate_vetoes(self):
        self.assertFalse(quality.losses([0, 100], [0, 100])["failed"])
        self.assertTrue(quality.losses([0, 100], [1, 90])["failed"])
        self.assertTrue(quality.losses([100]*50, [103]*50)["failed"])
        self.assertTrue(quality.losses([100]*50, [100]*49 + [113])["failed"])

    def test_execution_order_is_the_actual_target_and_decoder_failure_stops_first_sweep(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            paths = {arm: root / arm for arm in square.ORDER}
            for path in paths.values():
                path.touch()
            cli = root / "cli-repeat"
            seen = []

            def export(plan, work, label):
                seen.append(cli.resolve(strict=True).name)
                return dict(digest="a"*64)

            census = SimpleNamespace(HEAD=cli, inputs=dict, export=export, check_output=lambda *_: dict(decoded="b"*64))
            gate = SimpleNamespace(census=census, with_cpu_usage=lambda fn: fn)
            with patch.object(quality, "measure", return_value={"outputs": {"a"*64: dict(video_bytes=1)}}):
                square.measure(gate, {"scene": "demo"}, {}, root, paths)
            self.assertEqual(seen, list(square.ORDER + square.ORDER[::-1]) * 5)
            seen.clear()
            with patch.object(census, "check_output", side_effect=ValueError("seek mismatch")):
                with self.assertRaisesRegex(quality.QualityFailure, "seek mismatch"):
                    square.measure(gate, {"scene": "demo"}, {}, root, paths)
            self.assertEqual(seen, list(square.ORDER))
            self.assertFalse(cli.is_symlink())


if __name__ == "__main__":
    unittest.main()
