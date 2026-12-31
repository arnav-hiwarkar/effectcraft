"""Synthetic operating points only. No device or calibration is supplied."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from hardware_corpus import Cohort, environment


def hardware(key):
    return dict(renderer_identity="cpu", probe={"pair_key": key},
                calibration_key=None if key is None else f"{key:016x}")


class Calibration(unittest.TestCase):
    def test_first_unkeyed_probe_and_cross_scene_drift_are_refused(self):
        trial = Cohort()
        with self.assertRaises(ValueError):
            trial.observe(500, "head", hardware(None))
        trial.observe(500, "head", hardware(1))
        trial.observe(1000, "head", hardware(2))
        trial.observe(500, "head", hardware(1))
        with self.assertRaises(ValueError):
            trial.observe(500, "head", hardware(3))
        with self.assertRaises(ValueError):
            trial.observe(1000, "base", {"renderer_identity": "gpu"})

    def test_two_rates_cannot_share_one_key(self):
        trial = Cohort()
        trial.observe(500, "head", hardware(1))
        with self.assertRaises(ValueError):
            trial.observe(1000, "head", hardware(1))

    def test_linux_probe_matches_packaged_helper_and_explicit_node(self):
        with tempfile.TemporaryDirectory() as td, patch("hardware_corpus.sys.platform", "linux"):
            root = Path(td)
            helper = root / "bridge"
            with self.assertRaises(ValueError):
                environment("qsv", "gen", 128, helper)
            for name in ("ffmpeg", "ffmpeg.exe"):
                (root / name).touch()
            with self.assertRaises(ValueError):
                environment("qsv", "gen", None, helper)
            env = environment("qsv", "gen", 128, helper)
            self.assertEqual(Path(env["EFFECTCRAFT_HW_FFMPEG"]).parent, root)
            self.assertEqual(env["EFFECTCRAFT_HW_RENDER_NODE"], "/dev/dri/renderD128")
            self.assertNotIn("EFFECTCRAFT_HW_PAIR_V1", env)

    def test_independent_captures_cannot_count_the_same_original_twice(self):
        from hardware_table import prepare
        from run import digest

        def scored_scene(root, head, manifest, api, scene, case):
            return digest(root / scene), [case["capture_sha256"]]

        with tempfile.TemporaryDirectory() as td, patch("hardware_table._scene", scored_scene):
            root = Path(td)
            cases = {"demo": {"capture_sha256": "a" * 64}, "title": {"capture_sha256": "b" * 64}}
            for scene in cases:
                (root / scene).write_bytes(bytes(6))
            with self.assertRaisesRegex(ValueError, "title.*demo"):
                prepare(root, "build", "manifest", "nvenc", cases)
            (root / "title").write_bytes(bytes([1]) * 6)
            rows = prepare(root, "build", "manifest", "nvenc", cases)
            self.assertEqual(rows, [case["capture_sha256"] for case in cases.values()])

    def test_failed_builder_never_publishes_partial_stdout(self):
        from argparse import Namespace
        from hardware_corpus import replay, scenes, write
        from run import digest

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            identity = dict(api="nvenc", generation="test", render_node=None, head="a"*40,
                            binaries=dict(software="s", hardware="h", helper="p"))
            size = [1920, 1080]
            job = Namespace(calibration=identity, size=size, adapter="nvenc-probe",
                            sha256=identity["binaries"], frames=30, codec="hevc", kbps=[100, 200, 300, 400])
            hashes = {}
            for scene in scenes(size):
                folder = root / scene
                (folder / "capture").mkdir(parents=True)
                for name in ("capture/capture.jsonl", "scores.jsonl", "verification.json"):
                    (folder / name).touch()
                hashes[scene] = digest(folder / "capture/capture.jsonl")
            index = root / "cohort.json"
            write(index, dict(identity=identity, size=size, captures=hashes))
            args = Namespace(root=root, sha256=digest(index), action="table", builder=root / "builder")
            failure = subprocess.CalledProcessError(1, "builder", output="[{}]")
            with (patch("hardware_corpus.read_capture", return_value=(job, [{}, {}], [])),
                  patch("hardware_corpus.prepare", return_value=["row"]),
                  patch("hardware_corpus.subprocess.check_output", side_effect=failure)):
                with self.assertRaises(subprocess.CalledProcessError):
                    replay(args)
            self.assertFalse((root / "candidate.json").exists())

    def test_builder_can_narrow_the_sweep_but_cannot_invent_an_operating_point(self):
        from hardware_corpus import admitted_rates

        keys = {100: 1, 200: 2, 300: 3}
        rows = [dict(key=f"{n:016x}") for n in (2, 3)]
        self.assertEqual(admitted_rates(keys, rows), [200, 300])
        for invalid in ([], rows + [rows[0]], [dict(key="ffffffffffffffff")]):
            with self.assertRaises(ValueError):
                admitted_rates(keys, invalid)
