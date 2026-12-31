"""Synthetic installed-route receipts. No helper or device is launched."""
from argparse import Namespace
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from hardware_auto import audit, calibration_coverage, confirm, decision_table
from run import digest


class AutoReplay(unittest.TestCase):
    def setUp(self):
        self.key = "0000000000000010"
        self.cpu = dict(choice="BuiltInDefault", frames=30, renderer_identity="cpu",
                        probe=None, calibration_key=None,
                        encoder="HEVC, profile Main, 500 kbps, built-in software encoder (not a hardware encoder)")
        self.hw = dict(self.cpu, encoder=("HEVC, profile Main, 500 kbps, external encoder (hardware execution unverified): "
                                         "NVENC (helper reported forced IDR, 3 checked packets, device #1), main 8-bit 640x360 at 30/1, "
                                         "VBR request 500 kbps, verified"),
                       choice="LiveProbeAccepted", calibration_key=self.key,
                       probe=dict(pair_key=16, checked_packets=3))
        self.stale = dict(self.cpu, choice="OpenDeclined", encoder=(
            "HEVC, profile Main, 500 kbps, built-in software encoder (hardware encoding was not used: "
            "NVENC no matching hardware quality calibration)"))
        self.stale["encoder_report"] = self.stale["encoder"]

    def test_decline_must_have_the_expected_cause_and_software_output(self):
        expected = dict(self.cpu, movie_sha256="sw")
        confirm("stale", self.stale, expected, self.key, "sw", "nvenc", 500)
        for bad in (self.cpu, self.hw, dict(self.stale, encoder="provider busy"),
                    dict(self.stale, encoder=self.stale["encoder"].replace("NVENC", "QSV")),
                    dict(self.stale, encoder=self.stale["encoder"].replace("NVENC", "NVENC busy, QSV"))):
            with self.assertRaises(ValueError):
                confirm("stale", bad, expected, self.key, "sw", "nvenc", 500)
        with self.assertRaises(ValueError):
            confirm("stale", self.stale, expected, self.key, "different", "nvenc", 500)

    def test_stale_prefix_must_describe_only_software_settings(self):
        expected = dict(self.cpu, movie_sha256="sw")
        suffix = self.stale["encoder"].removeprefix("HEVC, profile Main, 500 kbps")
        for prefix, rate in (("H.264, 8000 kbps", 8000), ("HEVC (H.265), profile Main, 5000 kbps", 5000)):
            label = prefix + suffix + ", 30 direct CPU row packs"
            confirm("stale", dict(self.stale, encoder=label, encoder_report=label),
                    dict(expected, encoder=prefix + ", built-in software encoder (not a hardware encoder)"),
                    self.key, "sw", "nvenc", rate)
        for prefix in ("HEVC (H.265), profile Main 10, constant quality 75",
                       "HEVC, profile Main, 500 kbps, external encoder (hardware execution unverified): QSV "
                       "(helper reported forced IDR, 3 checked packets)",
                       "HEVC, QSV", "H.264, 8000 kbps, built-in software encoder"):
            label = prefix + suffix
            with self.subTest(prefix=prefix), self.assertRaises(ValueError):
                confirm("stale", dict(self.stale, encoder=label, encoder_report=label),
                        expected, self.key, "sw", "nvenc", 500)

    def test_stale_requires_one_complete_provider_refusal(self):
        expected = dict(self.cpu, movie_sha256="sw")
        cause = "no matching hardware quality calibration"
        nested = f"VT rate v1 probe or prepared settings unconfirmed ({cause})"
        for api in ("VideoToolbox", "nvenc", "qsv", "amf", "vaapi"):
            label = self.stale["encoder"].replace("NVENC", api.upper())
            if api == "VideoToolbox":
                label = label.replace(cause, nested)
            with self.subTest(api=api):
                for suffix in ("", ", 30 direct CPU row packs", ", 4 exact CPU preview lookup hits, 26 direct CPU row packs"):
                    confirm("stale", dict(self.stale, encoder=label + suffix, encoder_report=label + suffix), expected, self.key, "sw", api, 500)
                for bad in (label[:-1], label + ")", label + ", QSV busy)", label + label,
                            label.replace(cause, "busy"), label + ", 30 direct CPU row packs, AMF busy",
                            label.replace(cause, cause + ", QSV busy")):
                    with self.assertRaises(ValueError, msg=bad):
                        confirm("stale", dict(self.stale, encoder=bad, encoder_report=bad), expected, self.key, "sw", api, 500)
                with self.assertRaises(ValueError):
                    confirm("stale", dict(self.stale, encoder=label, encoder_report=label + ", QSV busy"),
                            expected, self.key, "sw", api, 500)
        with self.assertRaises(ValueError):
            confirm("stale", dict(self.stale, encoder=self.stale["encoder"].replace(cause, nested),
                                  encoder_report=self.stale["encoder"].replace(cause, nested)),
                    expected, self.key, "sw", "nvenc", 500)

    def test_provider_drift_cannot_reuse_a_good_movie(self):
        expected = dict(self.hw, movie_sha256="hw")
        for bad in (self.cpu, dict(self.hw, calibration_key="other"),
                    dict(self.hw, probe=dict(pair_key=16, checked_packets=1))):
            with self.assertRaisesRegex(ValueError, "did not open"):
                confirm("auto", bad, expected, self.key, "hw", "nvenc", 500)

    def test_installed_reports_must_agree_even_with_identical_keys_and_bytes(self):
        marker = ", automatic selection with installed BD-rate calibration"
        bridge = self.hw["encoder"]
        for arm, control in (("software", self.cpu), ("auto", self.hw)):
            expected = dict(control, movie_sha256="same")
            for label in (None, self.stale["encoder"], bridge.replace("NVENC", "QSV") + marker,
                          bridge, bridge + marker * 2, bridge.replace("main 8-bit", "main10 10-bit") + marker,
                          bridge.replace("request 500", "request 501") + marker):
                with self.subTest(arm=arm, label=label), self.assertRaises(ValueError):
                    confirm(arm, dict(control, encoder=label, encoder_report=label),
                            expected, self.key, "same", "nvenc", 500)

        software = self.cpu["encoder"]
        for arm, control, label in (("software", self.cpu, software), ("auto", self.hw, bridge + marker)):
            expected = dict(control, movie_sha256="same")
            for report in (None, label + " rejected", label.replace("500", "501")):
                with self.subTest(arm=arm, report=report), self.assertRaises(ValueError):
                    confirm(arm, dict(control, encoder=label, encoder_report=report),
                            expected, self.key, "same", "nvenc", 500)

        counted = software + ", 30 direct CPU row packs"
        confirm("software", dict(self.cpu, encoder=counted, encoder_report=counted),
                dict(self.cpu, movie_sha256="same"), self.key, "same", "nvenc", 500)
        for bad in (software + ", QSV busy", software.replace("HEVC", "HEVC, QSV")):
            with self.assertRaises(ValueError):
                confirm("software", dict(self.cpu, encoder=bad, encoder_report=bad),
                        dict(self.cpu, movie_sha256="same"), self.key, "same", "nvenc", 500)

    def test_replay_binds_settings_and_raw_report_to_scored_run(self):
        marker = ", automatic selection with installed BD-rate calibration"
        for arm, control, label in (("software", self.cpu, self.cpu["encoder"]),
                                    ("stale", self.cpu, self.stale["encoder"]),
                                    ("auto", self.hw, self.hw["encoder"] + marker)):
            expected = dict(control, movie_sha256="same")
            row = self.stale if arm == "stale" else control
            for bad in (label.replace("500 kbps", "501 kbps", 1), label.replace("HEVC, profile Main", "H.264"),
                        label.replace(", profile Main, 500 kbps", "")):
                with self.subTest(arm=arm, bad=bad), self.assertRaises(ValueError):
                    confirm(arm, dict(row, encoder=bad, encoder_report=bad), expected, self.key, "same", "nvenc", 500)
            refusal = ", hardware encoding was not used: NVENC busy"
            with self.subTest(arm=arm), self.assertRaises(ValueError):
                confirm(arm, dict(row, encoder=label, encoder_report=label + refusal),
                        expected, self.key, "same", "nvenc", 500)

    def test_auto_accepts_normalized_counters_but_requires_live_vt_readback(self):
        marker = ", automatic selection with installed BD-rate calibration"
        qsv = ("HEVC, profile Main, 500 kbps, external encoder (hardware execution unverified): QSV "
               "(helper reported forced IDR, 3 checked packets, device #1), main 8-bit 640x360 at 30/1, CBR request 500 kbps"
               + marker + ", AMF/QSV helper reported 30 inputs")
        row = dict(self.hw, encoder=qsv, encoder_report=qsv + ", 3 reads ahead, write waits 12 ns, host slot waits 2 (18 ns)")
        confirm("auto", row, dict(row, movie_sha256="same"), self.key, "same", "qsv", 500)

        full = row["encoder_report"].replace(", write waits", ", 23 writes ready, 1 dependent waits, 2 spare refusals, write waits")
        confirm("auto", dict(row, encoder_report=full), dict(row, movie_sha256="same"), self.key, "same", "qsv", 500)
        for bad in (full.replace("23 writes", "22 writes"), full.replace("2 spare", "3 spare"),
                    row["encoder_report"].replace("3 reads", "30 reads"), row["encoder_report"] + ", QSV busy"):
            with self.subTest(report=bad), self.assertRaises(ValueError):
                confirm("auto", dict(row, encoder_report=bad), dict(row, movie_sha256="same"), self.key, "same", "qsv", 500)
        truncated = full.partition(", host slot waits")[0]
        wrong_count = full.replace("30 inputs", "31 inputs").replace("23 writes", "24 writes")
        for identity, report in ((truncated, truncated), (qsv.replace("30 inputs", "31 inputs"), wrong_count)):
            with self.subTest(report=report), self.assertRaises(ValueError):
                confirm("auto", dict(row, encoder=identity, encoder_report=report),
                        dict(row, movie_sha256="same"), self.key, "same", "qsv", 500)

        vt = ("HEVC, profile Main, 500 kbps, hardware encoder: VideoToolbox (VT rate v1 plan requested, prepared "
              '{"codec":"hevc","profile":"main","bit_depth":8,"bitrate_kbps":500,"width":640,"height":360,"rate":[30,1],"keyint":30}), '
              "VT rate and timing read back at open") + marker
        row = dict(self.hw, choice="PreparedSettingsAccepted", probe=dict(pair_key=16, checked_packets=None),
                   encoder=vt + ", VT helper reported auto depth cap 4",
                   encoder_report=vt + ", VT helper reported auto depth 2/4 (trial), peak pending 2, submit 123 ns, host slot waits 2 (18 ns)")
        confirm("auto", row, dict(row, movie_sha256="same"), self.key, "same", "VideoToolbox", 500)

        full = row["encoder_report"].replace(
            ", host slot waits", ", forced 0 (0 ns), pool prefix 0 full 0 (0 ns), tail 1 (12 ns),"
            " 2 windows, last depth 2 at 30.000 fps, baseline 29.000 fps, host slot waits")
        full += (", VT helper reported 30 fresh inputs (30 planar), 0 repeats, 60 B read from slots,"
                 " 0 B copied to scratch, 0 B repacked, fill 5 ns")
        confirm("auto", dict(row, encoder_report=full), dict(row, movie_sha256="same"),
                self.key, "same", "VideoToolbox", 500)
        sparse = ", host input 60 B written, 0 B reused in slots (12 ns), 0 proven VT repeats"
        timer = (", host nv12 surface preparation 20/30 inputs, 60 B written, 8 ns of 100 ns"
                 " first input to flush (8.000%, at least 8%, sender only)")
        full = full.replace("30 planar", "10 planar")
        for suffix in (sparse, timer, sparse + timer):
            with self.subTest(suffix=suffix):
                confirm("auto", dict(row, encoder_report=full + suffix), dict(row, movie_sha256="same"),
                        self.key, "same", "VideoToolbox", 500)
        for bad in (timer + sparse, sparse + sparse, timer[:-1], timer.replace("20/30", "20/31"),
                    timer.replace("20/30", "31/30"), sparse.replace("60 B", "unknown B")):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                confirm("auto", dict(row, encoder_report=full + bad), dict(row, movie_sha256="same"),
                        self.key, "same", "VideoToolbox", 500)
        fixed = dict(row, encoder=vt + ", VT helper reported fixed depth 4/4",
                     encoder_report=row["encoder_report"].replace("auto depth 2/4 (trial)", "fixed depth 4/4"))
        confirm("auto", fixed, dict(row, movie_sha256="same"), self.key, "same", "VideoToolbox", 500)
        for bad in (row["encoder_report"].replace("2/4", "2/8"), row["encoder_report"] + ", VT busy"):
            with self.assertRaises(ValueError):
                confirm("auto", dict(row, encoder_report=bad), dict(row, movie_sha256="same"),
                        self.key, "same", "VideoToolbox", 500)

        for bad in (vt.replace(":640", ":1280"), vt.replace(":360", ":720"), vt.replace("[30,1]", "[60,1]"),
                    vt.replace(":500", ":501"), vt.replace('"hevc"', '"h264"'),
                    vt.replace('"main"', '"main10"'), vt.replace(":8", ":10")):
            with self.subTest(plan=bad), self.assertRaises(ValueError):
                confirm("auto", dict(row, encoder=bad, encoder_report=bad),
                        dict(row, movie_sha256="same"), self.key, "same", "VideoToolbox", 500)

        unverified = vt.replace("VT rate and timing read back at open", "no VT property audit")
        with self.assertRaises(ValueError):
            confirm("auto", dict(row, encoder=unverified, encoder_report=unverified),
                    dict(row, movie_sha256="same"), self.key, "same", "VideoToolbox", 500)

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

    def test_coverage_requires_each_candidate_to_match_the_sweep(self):
        job = Namespace(codec="hevc", size=[640, 360], frames=30)
        records = [{}, dict(target=500, arm="head", run=self.hw), {}]
        workload = dict(codec="hevc", bit_depth=8, width=640, height=360, frames=30, kbps=500)
        for change in (dict(frames=31), dict(kbps=750), dict(bit_depth=10), dict(codec="h264")):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "workload"):
                calibration_coverage(job, records, [dict(key=self.key, workload=dict(workload, **change))])
        with self.assertRaises(ValueError):
            calibration_coverage(job, records, [dict(key=self.key), dict(key="0000000000000011")])

    def test_installed_vt_requires_the_scored_bitrate_plan(self):
        self.check_discovery("VideoToolbox")

    def test_normal_discovery_and_conflicting_generation_are_separate_processes(self):
        self.check_discovery("nvenc")

    def check_discovery(self, api):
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
            identity = dict(api=api, generation="tested", binaries=dict(helper="bridge", hardware=digest(exe)))
            index = root / "cohort.json"
            index.write_text(json.dumps(dict(identity=identity, size=[640, 360], captures=dict(demo=digest(manifest)))))
            table = root / "candidate.json"
            table.write_text(json.dumps([dict(api=api, generation="tested", quality=[dict(key=self.key)])]))
            job = Namespace(calibration=identity, sha256=dict(hardware=digest(exe), project=digest(project)),
                            comp="Comp", codec="hevc", size=[640, 360], frames=30)
            if api == "VideoToolbox":
                plan = dict(codec="hevc", profile="main", bit_depth=8, bitrate_kbps=500,
                            width=640, height=360, rate=[30, 1], keyint=30)

                def prepared(settings):
                    return ("HEVC, profile Main, 500 kbps, hardware encoder: VideoToolbox "
                            f"(VT rate v1 plan requested, prepared {json.dumps(settings)}), "
                            "VT rate and timing read back at open")

                self.hw.update(choice="PreparedSettingsAccepted", probe=dict(pair_key=16, checked_packets=None),
                               encoder=prepared(plan), encoder_report=prepared(plan))
                refusal = self.stale["encoder"].replace("NVENC no matching hardware quality calibration",
                    "VideoToolbox VT rate v1 probe or prepared settings unconfirmed (no matching hardware quality calibration)")
                self.stale.update(encoder=refusal, encoder_report=refusal)
            records = [{}]
            for arm, row in (("base", self.cpu), ("head", self.hw)):
                movie = root / arm
                movie.write_text(arm)
                records.append(dict(target=500, arm=arm, run=dict(row, render_call_s=2 if arm == "base" else 1, movie_sha256=digest(movie))))
            records.append({})
            calls = []
            auto_seconds = 1
            auto_movie = "head"

            software = self.cpu["encoder"]
            automatic = ("HEVC, profile Main, 500 kbps, external encoder (hardware execution unverified): NVENC "
                         "(helper reported forced IDR, 3 checked packets, device #1), main 8-bit 640x360 at 30/1, VBR request 500 kbps,"
                         " automatic selection with installed BD-rate calibration")

            def launch(command, env, timeout):
                self.assertNotIn("EFFECTCRAFT_AUTO_HARDWARE", env)
                stale = "EFFECTCRAFT_HW_PAIR_GENERATION" in env
                mode = command[1]
                calls.append((mode, stale))
                auto = mode == "--auto" and not stale
                Path(command[5]).write_text(auto_movie if auto else "base")
                row = self.hw if auto else self.stale if stale else self.cpu
                if not stale:
                    label = automatic if auto else software
                    row = dict(row, encoder=label, encoder_report=label)
                return json.dumps(dict(row, render_call_s=auto_seconds if auto else 2, installed_helper_sha256="bridge", installed_table_sha256=digest(table)))

            args = Namespace(root=root, scene="demo", sha256=digest(index), project=project,
                             executable=exe, measure=False, calibration_receipt=False, replay_calibration=None, kbps=500, receipt=root / "result")

            def run_audit(output=launch):
                with (patch("hardware_auto.read_capture", return_value=(job, records, [])),
                      patch("hardware_auto.subprocess.check_output", output)):
                    audit(args)

            if api == "VideoToolbox":
                args.calibration_receipt = True
                marker = ", automatic selection with installed BD-rate calibration"
                automatic = prepared(plan) + marker
                run_audit()
                self.assertTrue(json.loads(args.receipt.read_text().splitlines()[-1])["route_verified"])
                missing = plan.copy()
                del missing["keyint"]
                for i, bad in enumerate((missing, dict(plan, keyint=60), dict(plan, keyint=0),
                                         dict(plan, keyint=True), dict(plan, keyint=30.0),
                                         dict(plan, max_kbps=1), dict(plan, frames=31, match_video_bytes=2000),
                                         dict(plan, quality_first=False))):
                    with self.subTest(plan=bad):
                        args.receipt = root / f"wrong-vt-{i}"
                        automatic = prepared(bad) + marker
                        with self.assertRaisesRegex(ValueError, "settings"):
                            run_audit()
                        rows = [json.loads(line) for line in args.receipt.read_text().splitlines()]
                        self.assertEqual(rows[-1]["run"]["encoder_report"], automatic)
                        for entry in rows:
                            self.assertFalse({"complete", "route_verified", "calibration_receipt"} & entry.keys())
                return

            run_audit()
            self.assertEqual(calls, [("--control", False), ("--auto", False), ("--auto", True)])
            result = json.loads(args.receipt.read_text().splitlines()[-1])
            self.assertTrue(result["route_verified"])
            self.assertEqual(result["calibration_coverage"]["candidate_kbps_range"], [500, 500])

            self.assertNotIn("calibration_receipt", result)
            args.calibration_receipt = True
            args.receipt = root / "verified"
            run_audit()
            proof = json.loads(args.receipt.read_text().splitlines()[-1])["calibration_receipt"]
            self.assertEqual(proof["speed_screen"], "unmeasured")
            self.assertEqual(proof["candidate_sha256"], digest(table))
            self.assertEqual(proof["key"], self.key)
            self.assertEqual(proof["routes"]["stale"]["movie_sha256"], digest(root / "base"))

            self.assertEqual(proof["declines"], {"auto": 0, "stale": 1})

            # Identical movie bytes must not certify a contradictory probe clause.
            valid = automatic
            for i, clause in enumerate(("device #0", "device #1, 4 checked packets", "device #1, QSV")):
                with self.subTest(clause=clause):
                    args.receipt = root / f"wrong-device-{i}"
                    automatic = valid.replace("device #1", clause)
                    with self.assertRaisesRegex(ValueError, "device"):
                        run_audit()
                    rows = [json.loads(line) for line in args.receipt.read_text().splitlines()]
                    self.assertEqual(rows[-1]["run"]["encoder_report"], automatic)
                    for entry in rows:
                        self.assertFalse({"complete", "route_verified", "calibration_receipt"} & entry.keys())
            automatic = valid

            # A second field must never hide a live decline or a different device.
            for arm, field, conflict in (
                (("--control", False), "choice", "LiveProbeAccepted"),
                (("--auto", False), "choice", "OpenDeclined"),
                (("--auto", False), "pair_key", 17),
                (("--auto", True), "choice", "BuiltInDefault"),
            ):
                def ambiguous_output(*args, **kwargs):
                    raw = launch(*args, **kwargs)
                    if calls[-1] != arm:
                        return raw
                    marker = f'"{field}":'
                    return raw.replace(marker, f'{marker} {json.dumps(conflict)}, {marker}', 1)

                with self.subTest(arm=arm, field=field):
                    args.receipt = root / f"duplicate-{conflict}"
                    with self.assertRaisesRegex(ValueError, "duplicate"):
                        run_audit(ambiguous_output)
                    self.assertEqual(calls[-1], arm)
                    for line in args.receipt.read_text().splitlines():
                        self.assertFalse({"complete", "route_verified", "calibration_receipt"} & json.loads(line).keys())

            args.receipt = root / "verified"
            prior = json.loads(args.receipt.read_text().splitlines()[-1])
            routes = proof["routes"]
            self.assertEqual((routes["hardware"]["requested"], routes["hardware"]["actual"],
                              routes["hardware"]["source"]), ("hardware", "external", "capture"))
            self.assertEqual(routes["hardware"]["movie_sha256"], routes["auto"]["movie_sha256"])
            self.assertEqual((routes["auto"]["requested"], routes["auto"]["actual"]), ("auto", "external"))
            self.assertEqual((routes["software"]["requested"], routes["software"]["actual"]), ("software", "software"))
            self.assertEqual((routes["stale"]["requested"], routes["stale"]["actual"]), ("auto", "software"))
            self.assertIn("no matching hardware quality calibration", routes["stale"]["fallback_reason"])

            # Replay a #304 footer (before decline counters) against fresh discovery.
            legacy = json.loads(json.dumps(prior))
            old = legacy["calibration_receipt"]
            old["version"] = 1
            del old["declines"], old["routes"]["hardware"]
            for route in old["routes"].values():
                for field in ("requested", "actual", "source", "fallback_reason"):
                    del route[field]
            args.replay_calibration = root / "prior"
            args.replay_calibration.write_text(json.dumps(legacy))
            args.receipt = root / "replayed"
            calls.clear()
            run_audit()
            self.assertEqual(calls, [("--control", False), ("--auto", False), ("--auto", True)])
            self.assertEqual(json.loads(args.receipt.read_text().splitlines()[-1])["calibration_receipt"], proof)

            args.replay_calibration.write_text(json.dumps(prior))
            original = automatic
            for before, after, error in (("NVENC", "QSV", "wrong provider"), ("VBR", "CBR", "settings"),
                                         ("640x360", "1280x720", "settings"), ("30/1", "60/1", "timing")):
                with self.subTest(change=after):
                    args.receipt = root / ("wrong-" + after.replace("/", "-"))
                    automatic = original.replace(before, after)
                    with self.assertRaisesRegex(ValueError, error):
                        run_audit()
                    rows = [json.loads(line) for line in args.receipt.read_text().splitlines()]
                    self.assertEqual(rows[-1]["run"]["encoder_report"], automatic)
                    for entry in rows:
                        self.assertNotIn("complete", entry)
                        self.assertNotIn("route_verified", entry)
                        self.assertNotIn("calibration_receipt", entry)
            automatic = original

            args.receipt = root / "changed-movie"
            auto_movie = "different"
            with self.assertRaisesRegex(ValueError, "bytes differ"):
                run_audit()
            self.assertNotIn("complete", json.loads(args.receipt.read_text().splitlines()[-1]))
            auto_movie = "head"

            args.receipt = root / "declined"
            with patch.object(self, "hw", self.stale), self.assertRaisesRegex(ValueError, "did not open"):
                run_audit()
            failure = json.loads(args.receipt.read_text().splitlines()[-1])
            self.assertEqual(failure["declines"], {"auto": 1, "stale": 0})
            self.assertNotIn("complete", failure)

            calls.clear()
            args.receipt = root / "rejected"
            # A last-key-wins parser would hide the conflicting forced route.
            for footer, field, value, conflict in (
                (prior, "actual", "software", "external"),
                (prior, "requested", "hardware", "auto"),
                (legacy, "choice", "BuiltInDefault", "OpenDeclined"),
            ):
                marker = f'"{field}": "{value}"'
                ambiguous = json.dumps(footer).replace(marker, f'"{field}": "{conflict}", {marker}', 1)
                args.replay_calibration.write_text(ambiguous)
                with self.subTest(field=field), self.assertRaises(ValueError):
                    run_audit()
                self.assertFalse(calls)
                self.assertFalse(args.receipt.exists())
            for path, value in [(("complete",), False), (("route_verified",), False),
                                (("calibration_receipt", "workload", "kbps"), 501),
                                (("calibration_receipt", "workload", "kbps"), 500.0),
                                (("calibration_receipt", "routes", "auto", "runs"), 0),
                                (("calibration_receipt", "routes", "auto", "runs"), True),
                                (("calibration_receipt", "routes", "hardware", "source"), "installed"),
                                (("calibration_receipt", "routes", "software", "actual"), "external"),
                                (("calibration_receipt", "routes", "stale", "fallback_reason"), "busy"),
                                (("calibration_receipt", "declines"), dict(auto=1, stale=0)),
                                (("calibration_receipt", "declines"), dict(auto=False, stale=True)),
                                (("calibration_receipt", "generation"), "old"),
                                (("calibration_receipt", "routes", "auto", "movie_sha256"), "wrong")]:
                with self.subTest(path=path):
                    changed = json.loads(json.dumps(prior))
                    target = changed
                    for part in path[:-1]:
                        target = target[part]
                    target[path[-1]] = value
                    args.replay_calibration.write_text(json.dumps(changed))
                    with self.assertRaises(ValueError):
                        run_audit()
                    self.assertFalse(calls)
                    self.assertFalse(args.receipt.exists())
            del prior["calibration_receipt"]["declines"]
            old["declines"] = dict(auto=1, stale=1)
            for invalid in (prior, legacy):
                args.replay_calibration.write_text(json.dumps(invalid))
                with self.assertRaisesRegex(ValueError, "decline counts"):
                    run_audit()
                self.assertFalse(calls)
            args.replay_calibration = None

            # A measured interior point can fail the quality screen. Replay
            # still verifies only the requested key at this one frame count.
            for rate, key in [(750, 17), (1000, 18), (1250, 19)]:
                records.insert(-1, dict(target=rate, arm="base", run=self.cpu))
                row = dict(self.hw, probe=dict(pair_key=key), calibration_key=f"{key:016x}")
                records.insert(-1, dict(target=rate, arm="head", run=row))
            workload = dict(codec="hevc", bit_depth=8, width=640, height=360, frames=30, kbps=1000)
            candidate = json.loads(table.read_text())
            candidate[0]["quality"].append(dict(key=f"{18:016x}", workload=workload))
            table.write_text(json.dumps(candidate))

            calls.clear()
            args.kbps = 750
            args.receipt = root / "gap"
            with self.assertRaisesRegex(ValueError, "operating point absent"):
                run_audit()
            self.assertFalse(calls)
            self.assertFalse(args.receipt.exists())

            args.kbps = 500
            args.measure = True
            args.receipt = root / "timed"
            calls.clear()
            records[1:-1] = records[1:-1] * 10
            run_audit()
            result = json.loads(args.receipt.read_text().splitlines()[-1])
            self.assertFalse(result["hold"])
            proof = result["calibration_receipt"]
            self.assertEqual(proof["workload"], dict(workload, kbps=500))
            self.assertEqual(proof["routes"]["auto"]["runs"], 10)
            self.assertEqual(proof["speed_screen"], "pass")
            coverage = result["calibration_coverage"]
            self.assertEqual(coverage["frames"], job.frames)
            self.assertEqual(coverage["candidate_kbps_range"], [500, 1000])
            self.assertEqual(coverage["candidate_kbps"], [500, 1000])
            self.assertEqual(coverage["excluded_kbps"], [750, 1250])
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
            self.assertEqual(result["calibration_receipt"]["speed_screen"], "hold")

            # A bad final control invalidates even twenty fast, correct jobs.
            args.receipt = root / "bad-stale"
            auto_seconds = 1
            self.stale["encoder"] = self.stale["encoder"].replace("NVENC", "QSV")
            with self.assertRaisesRegex(ValueError, "nvenc"):
                run_audit()
            rows = [json.loads(line) for line in args.receipt.read_text().splitlines()]
            self.assertEqual(rows[-1]["arm"], "stale")
            self.assertFalse(any(row.get("route_verified") or row.get("complete") for row in rows))
            self.assertFalse(any("calibration_receipt" in row for row in rows))
            self.assertFalse(any("calibration_coverage" in row for row in rows))
