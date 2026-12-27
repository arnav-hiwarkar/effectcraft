"""Synthetic installed-route receipts. No helper or device is launched."""
from argparse import Namespace
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from hardware_auto import audit, confirm, decision_table
from run import digest


class AutoReplay(unittest.TestCase):
    def setUp(self):
        self.key = "0000000000000010"
        self.cpu = dict(choice="BuiltInDefault", frames=30, renderer_identity="cpu",
                        probe=None, calibration_key=None)
        self.hw = dict(self.cpu, choice="LiveProbeAccepted", calibration_key=self.key,
                       probe=dict(pair_key=16, checked_packets=3))
        self.stale = dict(self.cpu, choice="OpenDeclined", encoder=(
            "HEVC, built-in software encoder (hardware encoding was not used: "
            "NVENC no matching hardware quality calibration)"))

    def test_decline_must_have_the_expected_cause_and_software_output(self):
        expected = dict(self.cpu, movie_sha256="sw")
        confirm("stale", self.stale, expected, self.key, "sw", "nvenc")
        for bad in (self.cpu, self.hw, dict(self.stale, encoder="provider busy"),
                    dict(self.stale, encoder=self.stale["encoder"].replace("NVENC", "QSV")),
                    dict(self.stale, encoder=self.stale["encoder"].replace("NVENC", "NVENC busy, QSV"))):
            with self.assertRaises(ValueError):
                confirm("stale", bad, expected, self.key, "sw", "nvenc")
        with self.assertRaises(ValueError):
            confirm("stale", self.stale, expected, self.key, "different", "nvenc")

    def test_provider_drift_cannot_reuse_a_good_movie(self):
        expected = dict(self.hw, movie_sha256="hw")
        for bad in (self.cpu, dict(self.hw, calibration_key="other"),
                    dict(self.hw, probe=dict(pair_key=16, checked_packets=1))):
            with self.assertRaises(ValueError):
                confirm("auto", bad, expected, self.key, "hw", "nvenc")

    def test_fast_capture_cannot_mask_installed_slowdown_or_tail_losses(self):
        software = [dict(self.cpu, render_call_s=4)] * 10
        fast = dict(self.hw, render_call_s=1)
        slow = dict(self.hw, render_call_s=5)
        capture = dict(base=software, head=[fast] * 10)
        replay = dict(software=software, auto=[slow] * 10, stale=[dict(self.stale, render_call_s=6)])
        result = decision_table(capture, replay)
        self.assertGreater(result["captured_hardware"]["paired_speed_vs_software"], 1)
        self.assertLess(result["installed"]["auto"]["paired_speed_vs_software"], 1)
        self.assertTrue(result["hold"])
        replay["auto"] = [fast] * 9 + [slow]
        self.assertFalse(decision_table(capture, replay)["hold"])
        replay["auto"][0] = slow
        result = decision_table(capture, replay)
        self.assertGreater(result["installed"]["auto"]["paired_speed_vs_software"], 1.5)
        self.assertTrue(result["hold"])
        for invalid in (self.hw, dict(fast, render_call_s=float("nan")), dict(fast, render_call_s=0)):
            replay["auto"][0] = invalid
            with self.assertRaises(ValueError):
                decision_table(capture, replay)

    def test_abba_boundary_uses_block_totals_and_adjacent_losses(self):
        software = [dict(self.cpu, render_call_s=t) for t in [2, 4] * 5]
        auto = [dict(self.hw, render_call_s=t) for t in [1, 1, 1, 2, 1, 3, 1, 4, 3, 3]]
        capture = dict(base=software, head=[auto[0]] * 10)
        replay = dict(software=software, auto=auto, stale=[dict(self.stale, render_call_s=30)])
        result = decision_table(capture, replay)
        installed = result["installed"]["auto"]
        self.assertEqual(installed["block_speedups"], [3, 2, 1.5, 1.2, 1])
        self.assertEqual(installed["paired_speed_vs_software"], 1.5)
        self.assertEqual(installed["slower_pairs"], 1)
        self.assertFalse(result["hold"])
        auto[5]["render_call_s"] += 0.01
        self.assertTrue(decision_table(capture, replay)["hold"])

    def test_normal_discovery_and_conflicting_generation_are_separate_processes(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            folder = root / "demo/capture"
            folder.mkdir(parents=True)
            manifest = folder / "capture.jsonl"
            manifest.touch()
            exe = root / "hardware_export"
            exe.touch()
            project = root / "project"
            project.touch()
            identity = dict(api="nvenc", generation="tested", binaries=dict(helper="bridge", hardware=digest(exe)))
            index = root / "cohort.json"
            index.write_text(json.dumps(dict(identity=identity, size=[640, 360], captures=dict(demo=digest(manifest)))))
            table = root / "candidate.json"
            table.write_text(json.dumps([dict(api="nvenc", generation="tested", quality=[dict(key=self.key)])]))
            job = Namespace(calibration=identity, sha256=dict(hardware=digest(exe), project=digest(project)),
                            comp="Comp", codec="hevc")
            records = [{}]
            for arm, row in (("base", self.cpu), ("head", self.hw)):
                movie = root / arm
                movie.write_text(arm)
                records.append(dict(target=500, arm=arm, run=dict(row, render_call_s=2 if arm == "base" else 1, movie_sha256=digest(movie))))
            records.append({})
            calls = []
            auto_seconds = 1

            def launch(command, env, timeout):
                self.assertNotIn("EFFECTCRAFT_AUTO_HARDWARE", env)
                stale = "EFFECTCRAFT_HW_PAIR_GENERATION" in env
                mode = command[1]
                calls.append((mode, stale))
                auto = mode == "--auto" and not stale
                Path(command[5]).write_text("head" if auto else "base")
                row = self.hw if auto else self.stale if stale else self.cpu
                return json.dumps(dict(row, render_call_s=auto_seconds if auto else 2, installed_helper_sha256="bridge", installed_table_sha256=digest(table)))

            args = Namespace(root=root, scene="demo", sha256=digest(index), project=project,
                             executable=exe, measure=False, kbps=500, receipt=root / "result")

            def run_audit():
                with (patch("hardware_auto.read_capture", return_value=(job, records, [])),
                      patch("hardware_auto.subprocess.check_output", launch)):
                    audit(args)

            run_audit()
            self.assertEqual(calls, [("--control", False), ("--auto", False), ("--auto", True)])
            self.assertTrue(json.loads(args.receipt.read_text().splitlines()[-1])["route_verified"])

            args.measure = True
            args.receipt = root / "timed"
            calls.clear()
            records[1:-1] = records[1:-1] * 10
            run_audit()
            result = json.loads(args.receipt.read_text().splitlines()[-1])
            self.assertFalse(result["hold"])
            self.assertEqual(result["installed"]["stale"]["choice"], "OpenDeclined")
            self.assertEqual(calls[:-1], [("--control", False), ("--auto", False),
                                          ("--auto", False), ("--control", False)] * 5)
            self.assertEqual(calls[-1], ("--auto", True))

            # A speed hold still leaves complete evidence for review.
            args.receipt = root / "slow"
            auto_seconds = 1.5
            with self.assertRaisesRegex(SystemExit, "below 1.5x"):
                run_audit()
            result = json.loads(args.receipt.read_text().splitlines()[-1])
            self.assertTrue(result["route_verified"])
            self.assertTrue(result["hold"])

            # A bad final control invalidates even twenty fast, correct jobs.
            args.receipt = root / "bad-stale"
            auto_seconds = 1
            self.stale["encoder"] = self.stale["encoder"].replace("NVENC", "QSV")
            with self.assertRaisesRegex(ValueError, "nvenc"):
                run_audit()
            rows = [json.loads(line) for line in args.receipt.read_text().splitlines()]
            self.assertEqual(rows[-1]["arm"], "stale")
            self.assertFalse(any(row.get("route_verified") or row.get("complete") for row in rows))
