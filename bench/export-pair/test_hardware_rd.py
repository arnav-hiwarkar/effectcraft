"""Synthetic crossover trials and reducer output, no device required."""
import unittest

from hardware_rd import curves, point


class HardwareRD(unittest.TestCase):
    def test_every_repetition_must_match_the_scored_movie_and_provider(self):
        rows = [dict(movie_sha256="a", renderer_identity="cpu", frames=30, choice="live",
                     encoder="a", probe={"key": 1}, wall_us=i) for i in range(1, 11)]
        self.assertLess(point(rows), max(r["wall_us"] for r in rows))
        for key in ("probe", "movie_sha256", "renderer_identity"):
            with self.assertRaises(ValueError):
                point(rows[:5] + [dict(rows[5], **{key: "changed"})] + rows[6:])
        with self.assertRaises(ValueError):
            point(rows[:-1])

    def test_mean_cannot_hide_a_slow_tail_or_chroma_rate_loss(self):
        lines = [f"{name} 20 40 -1 0 12 11" for name in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct")]
        self.assertTrue(curves("\n".join(lines))["tenfold_across_curves"])
        lines[-1] = "VMAF-worst-5pct 20 40 -1 0 12 0.8"
        lines[2] = "V 20 40 3 4 12 11"
        report = curves("\n".join(lines))
        self.assertFalse(report["tenfold_across_curves"])
        self.assertEqual(set(report["hold"]), {"V", "VMAF-worst-5pct"})
        with self.assertRaises(ValueError):
            curves("\n".join(lines[:-1]))


class DeferredEvidence(unittest.TestCase):
    def test_table_keeps_actual_conservative_block_times(self):
        from hardware_rd import ORDER
        from hardware_table import timings

        rows = [dict(arm=arm, run=dict(wall_us=i+1)) for i, arm in enumerate(ORDER)]
        self.assertEqual(timings(rows, "base"), [1, 5, 9, 13, 17])
        self.assertEqual(timings(rows, "head"), [3, 7, 11, 15, 19])
        with self.assertRaises(ValueError):
            timings(rows[1:], "base")

    def test_one_bad_frame_blocks_an_otherwise_fast_vt_target(self):
        from hardware_rd import screen

        control = dict(video_bytes=1000, luma_sse=[100] * 100)
        fast = dict(video_bytes=1100, luma_sse=[100] * 100)
        self.assertTrue(screen(control, 10, fast, 1)["candidate"])
        fast["luma_sse"][57] = 200
        report = screen(control, 10, fast, 1)
        self.assertGreater(report["mean_delta_y_db"], -.1)
        self.assertFalse(report["candidate"])

    def test_forced_bridge_requires_matching_live_provider_and_packet_count(self):
        from argparse import Namespace
        from hardware_rd import verify_pair

        args = Namespace(frames=30, size=[640, 360], codec="hevc", adapter="nvenc-probe")
        label = ("HEVC, profile Main, 100 kbps, external encoder (hardware execution unverified): NVENC "
                 "(helper reported forced IDR, 3 checked packets, device #1), main 8-bit 640x360 at 30/1, VBR request 100 kbps,")
        row = dict(index=1, frames=30, renderer_identity="cpu", wall_us=1, encoder=label, encoder_report=label,
                   choice="LiveProbeAccepted", probe={"checked_packets": 3})
        verify_pair(row, "head", 1, args, "cpu", 100, None)
        for api, count in (("QSV", 4), ("NVENC", 7), ("VAAPI", 3), ("MF", 3), ("AMF", 3), ("D3D12VA", 3)):
            actual = label.replace("NVENC", api).replace("3 checked", f"{count} checked")
            run = dict(row, encoder=actual, encoder_report=actual, probe={"checked_packets": count})
            verify_pair(run, "head", 1, Namespace(frames=30, size=[640, 360], codec="hevc", adapter=f"{api.lower()}-probe"), "cpu", 100, None)
        second = label.replace("device #1", "device #12")
        verify_pair(dict(row, encoder=second, encoder_report=second), "head", 1, args, "cpu", 100, None)
        for clause in ("device #0", "device #01", "device #", "device #-1", "gpu", "device #1, 4 checked packets",
                       "device #1, device #2", "device #1, QSV", "device #1 (QSV)"):
            bad = label.replace("device #1", clause)
            with self.subTest(clause=clause), self.assertRaisesRegex(ValueError, "device"):
                verify_pair(dict(row, encoder=bad, encoder_report=bad), "head", 1, args, "cpu", 100, None)
        for suffix in (" device #2", " 4 checked packets"):
            with self.subTest(suffix=suffix), self.assertRaisesRegex(ValueError, "device"):
                verify_pair(dict(row, encoder=label + suffix, encoder_report=label + suffix),
                            "head", 1, args, "cpu", 100, None)
        # Host reports the live probe and may repeat the request in its summary.
        for mode in ("VBR", "CBR"):
            live = label.replace("VBR", mode)
            for suffix in (f" driver controls unverified, {mode} request 100 kbps,",
                           " driver controls unverified, bitrate request 100 kbps,"):
                verify_pair(dict(row, encoder=live + suffix, encoder_report=live + suffix),
                            "head", 1, args, "cpu", 100, None)
        for bad in (label.replace("640x360", "1280x720"), label.replace("30/1", "60/1"),
                    label.replace("main 8-bit", "main10 10-bit"), label.replace("main", "high"),
                    label.replace("main 8-bit", "main 10-bit"), label.replace("request 100", "request 200"), label.replace("100", "101", 1),
                    label.replace("HEVC, profile Main", "H.264"), label.partition("VBR")[0],
                    label + " VBR request 200 kbps,", label + " CBR request 100 kbps,"):
            with self.subTest(report=bad), self.assertRaises(ValueError):
                verify_pair(dict(row, encoder=bad, encoder_report=bad), "head", 1, args, "cpu", 100, None)
        wrong = label.replace("NVENC", "QSV")
        fallback = f"HEVC, built-in software encoder (hardware encoding was not used: {label})"
        automatic = label + " automatic selection with installed BD-rate calibration"
        for change in (dict(encoder=automatic, encoder_report=automatic), dict(encoder=wrong, encoder_report=wrong), dict(encoder_report=wrong),
                       dict(encoder=fallback, encoder_report=fallback), dict(choice="PreparedSettingsAccepted"),
                       *(dict(probe={"checked_packets": n}) for n in (None, 0, 3.0, 4))):
            with self.subTest(change=change), self.assertRaises(ValueError):
                verify_pair(dict(row, **change), "head", 1, args, "cpu", 100, None)

    def test_forced_vt_binds_prepared_settings_to_h264_job(self):
        from argparse import Namespace
        from hardware_rd import verify_pair

        args = Namespace(frames=30, size=[640, 360], codec="h264", adapter="vt-probe")
        plan = '{"codec":"h264","profile":"high","bit_depth":8,"bitrate_kbps":500,"width":640,"height":360,"rate":[30,1],"keyint":30}'

        def check(payload):
            label = ("H.264, 500 kbps, hardware encoder: VideoToolbox "
                     f"(VT rate v1 plan requested, prepared {payload})")
            row = dict(index=1, frames=30, renderer_identity="cpu", wall_us=1, encoder=label, encoder_report=label,
                       choice="PreparedSettingsAccepted", probe={"checked_packets": None})
            verify_pair(row, "head", 1, args, "cpu", 500, None)

        check(plan)
        invalid_intervals = (plan.replace('"keyint":30', f'"keyint":{value}')
                             for value in ("0", "-1", "true", "30.0", '"30"', "2147483648"))
        for bad in (plan.replace(',"keyint":30', ''), *invalid_intervals,
                    plan[:-1] + ',"max_kbps":1}', plan[:-1] + ',"frames":31,"match_video_bytes":2000}',
                    plan[:-1] + ',"vt_quality_permille":500}', "{}", "null", plan[:-1],
                    plan.replace("h264", "hevc"), plan.replace("high", "main"),
                    plan.replace(":8", ":10"), plan.replace(":8", ":8.0"), plan.replace(":500", ":501"),
                    plan.replace(":640", ":1280"), plan.replace(":360", ":720"),
                    plan.replace("[30,1]", "[60,1]"), plan.replace("[30,1]", "[30,true]"),
                    plan.replace('"width":640,', ''), plan.replace(',"rate":[30,1]', ''),
                    plan.replace(":500", ':501,"bitrate_kbps":500')):
            with self.subTest(plan=bad), self.assertRaises(ValueError):
                check(bad)

    def test_ladder_cannot_collapse_at_engine_bitrate_limits(self):
        from argparse import Namespace
        from pathlib import Path
        import tempfile
        from hardware_rd import validate

        with tempfile.TemporaryDirectory() as td:
            source = Path(td) / "original"
            source.write_bytes(bytes(6))
            job = Namespace(size=[2, 2], frames=1, codec="hevc", reference=source, kbps=[50, 100, 200, 500000])
            validate(job)
            for rates in ([1, 2, 300, 400], [100, 200, 500001, 500002]):
                job.kbps = rates
                with self.subTest(rates=rates), self.assertRaises(ValueError):
                    validate(job)

    def test_replay_checks_all_runs_and_both_retained_movies(self):
        import argparse
        import json
        from pathlib import Path
        import tempfile
        from unittest.mock import patch
        from hardware_rd import capture, read_capture

        def fake_export(command, timeout, env=None):
            control = command[1] == "--control"
            Path(command[5]).write_bytes(command[1].encode())
            label = f"HEVC, profile Main, {command[-1]} kbps, " + (
                "built-in software encoder (not a hardware encoder)" if control else
                'hardware encoder: VideoToolbox (VT rate v1 plan requested, prepared '
                + json.dumps(dict(codec="hevc", profile="main", bit_depth=8, width=2, height=2, rate=[30, 1],
                                  keyint=keyint, bitrate_kbps=int(command[-1]))) + ")")
            identity = label if control else label + ", VT helper reported auto depth cap 4"
            report = label if control else label + ", VT helper reported auto depth 2/4, peak pending 2, submit 123 ns, host slot waits 2 (18 ns)"
            if not control:
                report += (", host nv12 surface preparation 1/1 inputs, 6 B written, 7 ns of 100 ns"
                           " first input to flush (7.000%, below 8%, sender only)")
            return json.dumps(dict(renderer_identity="cpu", frames=1, encoder=identity, encoder_report=report,
                                   choice="BuiltInDefault" if control else "PreparedSettingsAccepted",
                                   probe=None if control else {"pair_key": 3, "checked_packets": None},
                                   calibration_key=None if control else f"{3:016x}"))

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            source = root / "original"
            source.write_bytes(bytes(6))
            args = argparse.Namespace(size=[2, 2], frames=1, kbps=[100, 200, 300, 400], codec="hevc",
                                      comp="Comp", project=source, reference=source, hardware=source,
                                      software=source, probe=f"vt-probe={source}")
            with patch("hardware_rd.subprocess.check_output", fake_export):
                failed = root / "invalid"
                failed.mkdir()
                keyint = 0
                with self.assertRaisesRegex(ValueError, "VT plan"):
                    capture(args, failed)
                for line in (failed / "capture.jsonl").read_text().splitlines():
                    self.assertNotIn("captured", json.loads(line))
                keyint = 30
                capture(args, root)
            _, records, samples = read_capture(root, source)
            self.assertEqual(len(samples), 8)
            # Uniform substitutions survive the within-arm stability check.
            manifest = root / "capture.jsonl"
            text = manifest.read_text()
            # A contradictory first field disappears if parsing keeps only the last.
            for field, original, conflict in [
                    ("choice", '"choice": "BuiltInDefault"', '"choice": "PreparedSettingsAccepted"'),
                    ("pair_key", '"pair_key": 3', '"pair_key": 4')]:
                def ambiguous(*args, **kwargs):
                    return fake_export(*args, **kwargs).replace(original, conflict + ", " + original)

                failed = root / field
                failed.mkdir()
                with self.subTest(field=field, phase="capture"), patch("hardware_rd.subprocess.check_output", ambiguous):
                    with self.assertRaisesRegex(ValueError, "duplicate"):
                        capture(args, failed)
                    self.assertNotIn('"captured"', (failed / "capture.jsonl").read_text())
                manifest.write_text(text.replace(original, conflict + ", " + original))
                with self.subTest(field=field, phase="replay"), self.assertRaisesRegex(ValueError, "duplicate"):
                    read_capture(root, source)
            for old, new in [("PreparedSettingsAccepted", "LiveProbeAccepted"),
                             ('"checked_packets": null', '"checked_packets": 3'),
                             ("VideoToolbox", "QSV"), ("vt-probe", "qsv-probe"),
                             ("not a hardware encoder", "hardware encoding was not used: busy")]:
                manifest.write_text(text.replace(old, new))
                with self.subTest(new=new), self.assertRaises(ValueError):
                    read_capture(root, source)
            manifest.write_text(text)
            movie = samples[-1][2]
            original = movie.read_bytes()
            movie.write_bytes(b"substitute")
            with self.assertRaises(ValueError):
                read_capture(root, source)
            movie.write_bytes(original)
            source.write_bytes(bytes([1]) * 6)
            with self.assertRaises(ValueError):
                read_capture(root, source)
            source.write_bytes(bytes(6))
            for change in (records[:-1], records[:1] + records[2:], records[:1] + records[2:4] + records[1:2] + records[4:]):
                (root / "capture.jsonl").write_text("".join(json.dumps(row) + "\n" for row in change))
                with self.assertRaises(ValueError):
                    read_capture(root, source)


class Offload(unittest.TestCase):
    def test_render_overlap_limits_encoder_savings(self):
        from hardware_rd import encoder_ceiling

        row = dict(wall_us=12_000_000, stages_s=dict(job=10, render=9, encode=8, write=1))
        self.assertAlmostEqual(encoder_ceiling(row), 12 / 11)
        row["stages_s"]["render"] = 1
        self.assertAlmostEqual(encoder_ceiling(row), 12 / 4)
        for update in (dict(job=13), dict(write=None), dict(encode_write=1), dict(encode=float("nan"))):
            self.assertIsNone(encoder_ceiling(dict(row, stages_s=dict(row["stages_s"], **update))))

    def test_missing_cpu_sample_cannot_become_an_idle_core_claim(self):
        from hardware_rd import resources

        row = dict(wall_us=500_000, frames=100, child_cpu_us=1_500_000, pictures_per_output=2)
        result = resources([row] * 10)
        self.assertEqual(result["average_cores"], 3)
        self.assertEqual(result["child_cpu_ms_per_frame"], 15)
        self.assertIsNone(result["model_free_encoder_speed"])
        result = resources([row] * 9 + [dict(row, child_cpu_us=None)])
        self.assertIsNone(result["average_cores"])
        self.assertEqual(result["pictures_per_output"], 2)


class WindowsComparison(unittest.TestCase):
    def test_one_slow_rate_or_one_chroma_regression_holds_native_replacement(self):
        from hardware_rd import native_summary

        rows = [f"{name} 20 40 0 0 1 1" for name in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct")]
        self.assertFalse(native_summary("\n".join(rows), [1, 1], [1, 1])["hold"])
        rows[1] = "U 20 40 0.01 0.01 2 1"
        result = native_summary("\n".join(rows), [2, .999], [1, 1])
        self.assertEqual(set(result["hold"]), {"U", "same-target wall time"})

    def test_pooled_medians_can_hide_a_slowdown_in_three_of_five_blocks(self):
        from hardware_rd import native_summary, paired_speed
        from statistics import median

        base = [10, 20, 30, 40, 50]
        head = [11, 21, 5, 41, 45]
        self.assertGreater(median(base) / median(head), 1)
        def runs(times):
            return [dict(wall_us=t) for t in times for _ in range(2)]
        paired = paired_speed(runs(base), runs(head))
        self.assertLess(paired, 1)
        report = "\n".join(f"{name} 20 40 0 0 1 1" for name in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct"))
        self.assertIn("paired wall time", native_summary(report, [median(base) / median(head)], [paired])["hold"])
        with self.assertRaises(ValueError):
            paired_speed(runs(base), runs(head)[:-1])

    def test_native_capture_rejects_substitution_on_replay(self):
        import argparse
        import json
        from pathlib import Path
        import tempfile
        from unittest.mock import patch
        from hardware_rd import capture, read_capture

        def fake(command, timeout, env):
            api = command[2].split("-")[0].upper()
            mode = env["EFFECTCRAFT_HW_RATE"].upper()
            Path(command[5]).write_bytes(api.encode())
            label = (f"HEVC, profile Main, {command[-1]} kbps, external encoder (hardware execution unverified): {api} "
                     f"(helper reported forced IDR, 3 checked packets, device #1), main 8-bit 2x2 at 30/1, {mode} request {command[-1]} kbps,")
            return json.dumps(dict(renderer_identity="cpu", frames=1, encoder=label, encoder_report=label,
                                   choice="LiveProbeAccepted", probe={"pair_key": 3, "checked_packets": 3}))

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            source = root / "original"
            source.write_bytes(bytes(6))
            args = argparse.Namespace(size=[2, 2], frames=1, kbps=[100, 200, 300, 400], codec="hevc",
                                      comp="Comp", project=source, reference=source, hardware=source,
                                      software=source, probe=f"d3d12va-probe={source}", native="qsv")
            (root / "ffmpeg.exe").touch()
            for native in ("nvenc", "amf", "qsv"):
                for mode in ("cbr", "vbr"):
                    directory = root / f"{native}-{mode}"
                    directory.mkdir()
                    args.native, args.native_rate = native, mode
                    with patch("hardware_rd.subprocess.check_output", fake):
                        capture(args, directory)
                    job, _, samples = read_capture(directory, source)
                    self.assertEqual(job.native_rate, mode)
                    self.assertEqual({movie.read_bytes() for _, _, movie, _ in samples}, {native.upper().encode(), b"D3D12VA"})
            manifest = directory / "capture.jsonl"
            text = manifest.read_text()
            for original, replacement in [("QSV", "D3D12VA"), ("VBR", "CBR"), ("100 kbps", "200 kbps")]:
                manifest.write_text(text.replace(original, replacement))
                with self.assertRaises(ValueError):
                    read_capture(directory, source)

            # A matching display label must not mask a different raw provider,
            # a prepared-only session or an earlier rejected provider.
            candidate = json.loads(text.splitlines()[2])["run"]
            label = candidate["encoder"]
            other = label.replace("D3D12VA", "QSV")
            mixed = other + " rejected: " + label
            fallback = f"HEVC, built-in software encoder (hardware encoding was not used: {label})"
            for change in (dict(encoder_report=other), dict(encoder=label.partition("VBR")[0]), dict(probe={"checked_packets": 0}),
                           dict(choice="PreparedSettingsAccepted"), dict(encoder=mixed, encoder_report=mixed),
                           dict(encoder=fallback, encoder_report=fallback)):
                rows = [json.loads(line) for line in text.splitlines()]
                for record in rows[1:-1]:
                    if record["arm"] == "head" and record["target"] == 100:
                        record["run"].update(change)
                manifest.write_text("".join(json.dumps(row) + "\n" for row in rows))
                with self.subTest(change=change), self.assertRaises(ValueError):
                    read_capture(directory, source)
