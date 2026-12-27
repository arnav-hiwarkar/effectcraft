"""Synthetic installed-route receipts. No helper or device is launched."""
from argparse import Namespace
from contextlib import contextmanager
import json
from pathlib import Path
from subprocess import CompletedProcess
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

    @contextmanager
    def replay(self):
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
            trial = Namespace(auto_seconds=1, stale_helper="bridge")

            def launch(command, env, timeout):
                self.assertNotIn("EFFECTCRAFT_AUTO_HARDWARE", env)
                stale = "EFFECTCRAFT_HW_PAIR_GENERATION" in env
                mode = command[1]
                calls.append((mode, stale))
                auto = mode == "--auto" and not stale
                Path(command[5]).write_text("head" if auto else "base")
                row = self.hw if auto else self.stale if stale else self.cpu
                return json.dumps(dict(row, render_call_s=trial.auto_seconds if auto else 2,
                                       installed_helper_sha256=trial.stale_helper if stale else "bridge",
                                       installed_table_sha256=digest(table)))

            args = Namespace(root=root, scene="demo", sha256=digest(index), project=project,
                             executable=exe, fleet=None, measure=False, kbps=500, receipt=root / "result")

            with (patch("hardware_auto.read_capture", return_value=(job, records, [])),
                  patch("hardware_auto.subprocess.check_output", launch)):
                yield args, trial, calls, records

    def test_normal_discovery_and_conflicting_generation_are_separate_processes(self):
        with self.replay() as (args, trial, calls, records):
            root = args.root
            audit(args)
            self.assertEqual(calls, [("--control", False), ("--auto", False), ("--auto", True)])
            self.assertTrue(json.loads(args.receipt.read_text().splitlines()[-1])["route_verified"])

            args.measure = True
            args.receipt = root / "timed"
            calls.clear()
            records[1:-1] = records[1:-1] * 10
            audit(args)
            result = json.loads(args.receipt.read_text().splitlines()[-1])
            self.assertFalse(result["hold"])
            self.assertEqual(result["installed"]["stale"]["choice"], "OpenDeclined")
            self.assertEqual(calls[:-1], [("--control", False), ("--auto", False),
                                          ("--auto", False), ("--control", False)] * 5)
            self.assertEqual(calls[-1], ("--auto", True))

            args.fleet = root / "movies"
            # A speed hold still leaves complete evidence for review.
            args.receipt = root / "slow"
            trial.auto_seconds = 1.5
            with self.assertRaisesRegex(SystemExit, "below 1.5x"):
                audit(args)
            result = json.loads(args.receipt.read_text().splitlines()[-1])
            self.assertTrue(result["route_verified"])
            self.assertTrue(result["hold"])

            # A bad final control invalidates even twenty fast, correct jobs.
            args.receipt = root / "bad-stale"
            trial.auto_seconds = 1
            trial.stale_helper = "changed"
            with self.assertRaisesRegex(ValueError, "installed helper"):
                audit(args)
            trial.stale_helper = "bridge"
            args.receipt = root / "busy"
            with patch.dict(self.stale, {"encoder": "provider busy"}), self.assertRaisesRegex(ValueError, "nvenc"):
                audit(args)
            args.receipt = root / "wrong-provider"
            self.stale["encoder"] = self.stale["encoder"].replace("NVENC", "QSV")
            with self.assertRaisesRegex(ValueError, "nvenc"):
                audit(args)
            rows = [json.loads(line) for line in args.receipt.read_text().splitlines()]
            self.assertEqual(rows[-1]["arm"], "stale")
            self.assertFalse(any(row.get("route_verified") or row.get("complete") for row in rows))

    def test_installed_fleet_requires_every_scored_movie_and_best_serial_gate(self):
        with self.replay() as (args, _, _, records):
            root = args.root
            args.measure = True
            records[1:-1] = records[1:-1] * 10
            args.fleet = root / "movies"
            batch = []
            for i in range(5):
                for lane in [0] * 8 + [1] * 8 + [0, 1] * 4:
                    batch.append(dict(self.hw if lane else self.cpu, lane=lane,
                                      file_sha256=digest(root / ("head" if lane else "base")),
                                      installed_helper_sha256="bridge", installed_table_sha256=digest(root / "candidate.json")))
                batch.append(dict(round=i))
            batch.append(dict(project_sha256=digest(args.project), jobs_per_batch=8,
                              throughput_gate_passed=True))

            def fleet(command, env, stdout, check):
                self.assertEqual(command[1], "--fleet")
                self.assertEqual(command[-2:], [args.fleet, "auto"])
                self.assertNotIn("EFFECTCRAFT_HW_PAIR_GENERATION", env)
                return CompletedProcess(command, 0, "\n".join(map(json.dumps, batch)).encode())

            with patch("hardware_auto.subprocess.run", fleet):
                args.receipt = root / "batch"
                audit(args)
                result = json.loads(args.receipt.read_text().splitlines()[-1])
                self.assertTrue(result["installed_fleet"]["throughput_gate_passed"])
                self.assertFalse(result["hold"])

                # The last concurrent Auto job cannot hide behind good batch timings.
                for field, value in (("choice", "OpenDeclined"), ("file_sha256", "changed"),
                                     ("installed_table_sha256", "other")):
                    args.receipt = root / field
                    with patch.dict(batch[-3], {field: value}), self.assertRaises(ValueError):
                        audit(args)
                    self.assertNotIn('"route_verified"', args.receipt.read_text())

                args.receipt = root / "truncated"
                missing = batch.pop(-3)
                with self.assertRaisesRegex(ValueError, "incomplete"):
                    audit(args)
                batch.insert(-2, missing)
                batch[-1]["throughput_gate_passed"] = False
                args.receipt = root / "straggler"
                with self.assertRaisesRegex(SystemExit, "best serial batch"):
                    audit(args)
                self.assertTrue(json.loads(args.receipt.read_text().splitlines()[-1])["hold"])
