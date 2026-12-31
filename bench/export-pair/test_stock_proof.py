"""A clean median must never hide a single altered picture or resource spike."""
import unittest
from unittest.mock import patch

import run
import stock_proof as proof


class StockProof(unittest.TestCase):
    def setUp(self):
        self.case = run.SMOKE[0]
        self.hashes = {"base": "a" * 64, "stock": "b" * 64}
        counters = dict.fromkeys(run.CPU_FIELDS + run.SWAP_FIELDS, 0)
        counters["idle"] = 100
        self.rows = [
            dict(binary=side, sha256=digest, case=self.case, rep=i, threads=4,
                 host_delta=counters, wall_s=1, process_s=2, cpu_s=3, max_rss_kib=100,
                 size=500, file_sha256="c" * 64,
                 video=dict(width=self.case[2], height=self.case[3], codec_name="rawvideo", pix_fmt="rgb24"),
                 frames_sha256=[f"{n:064x}" for n in range(self.case[-1])])
            for i in range(proof.REPEAT)
            for side, digest in (reversed(self.hashes.items()) if i % 2 else self.hashes.items())
        ]

    def blockers(self):
        return proof.screen(self.rows, [self.case], self.hashes, False)[0]["blockers"]

    def test_switches_outside_the_reviewed_trials_are_listed(self):
        reads = {"head": ["GOP_RAM", "TESSERA", "OLD"], proof.RELEASE: ["OLD"]}

        def grep(*args):
            return "\n".join(f'var("EFFECTCRAFT_{name}")' for name in reads[args[3]])

        with patch.object(proof, "git", grep):
            self.assertEqual(proof.unreviewed("head"), ["EFFECTCRAFT_TESSERA"])

    def test_stock_capture_schedule(self):
        # The runner starts the next case with the opposite arm.
        second = run.SMOKE[1]
        frames = [f"{n:064x}" for n in range(second[-1])]
        other = [dict(row, case=list(second), frames_sha256=frames) for row in self.rows]
        for i in range(0, len(other), 2):
            other[i:i + 2] = reversed(other[i:i + 2])
        cases = proof.screen(self.rows + other, run.SMOKE[:2], self.hashes, False)
        self.assertFalse(any(case["blockers"] for case in cases))

        # Both mutations preserve every case's internal arm and pair order.
        for fault, rows in {
            "reversed blocks": other + self.rows,
            "split first pair": self.rows[:1] + other + self.rows[1:],
        }.items():
            with self.subTest(fault=fault):
                for result in proof.screen(rows, run.SMOKE[:2], self.hashes, False):
                    self.assertIn("INVALID_SCHEDULE", result["blockers"])
                    self.assertFalse(result["medians_base_stock"])

        for fault, rows in {
            "last pair reversed": self.rows[:-2] + self.rows[-2:][::-1],
            "fixed order": sorted(self.rows, key=lambda row: (row["rep"], row["binary"])),
            "wrong threads": [dict(row, threads=8) for row in self.rows],
            "boolean repetition": [dict(self.rows[0], rep=False), *self.rows[1:]],
        }.items():
            with self.subTest(fault=fault):
                result, = proof.screen(rows, [self.case], self.hashes, False)
                self.assertIn("INVALID_SCHEDULE", result["blockers"])
                self.assertFalse(result["medians_base_stock"])

    def test_matching_streams_must_fit_the_requested_export(self):
        for scene, codec, name, pix, wrong_pix in (
            ("moving", "main10", "hevc", "yuv420p10le", "yuv420p"),
            ("alpha", "prores", "prores", "yuva444p10le", "yuv444p10le"),
        ):
            case = (scene, codec, *self.case[2:])
            video = dict(width=case[2], height=case[3], codec_name=name, pix_fmt=pix)
            for stream in (video, {}, dict(video, pix_fmt=" "), dict(video, width=case[2] // 2),
                           dict(video, codec_name="h264"), dict(video, pix_fmt=wrong_pix)):
                with self.subTest(case=case, stream=stream):
                    rows = [dict(row, case=case, video=stream) for row in self.rows]
                    result, = proof.screen(rows, [case], self.hashes, False)
                    if stream == video:
                        self.assertFalse(result["blockers"])
                    else:
                        self.assertIn("INVALID_STREAM", result["blockers"])
                        self.assertFalse(result["medians_base_stock"])

    def test_main10_sample_formats(self):
        case = next(case for case in run.SMOKE if case[1] == "main10")
        frames = [f"{n:064x}" for n in range(case[-1])]
        for pix in ("yuv420p10le", "yuv420p10be", "p010le", "p010be", "yuv410p"):
            with self.subTest(pix=pix):
                video = dict(width=case[2], height=case[3], codec_name="hevc", pix_fmt=pix)
                rows = [dict(row, case=case, video=video, frames_sha256=frames)
                        for row in self.rows]
                result, = proof.screen(rows, [case], self.hashes, False)
                if pix == "yuv410p":  # 8-bit despite the digits in the subsampling name.
                    self.assertEqual(result["status"], "INVALID_STREAM")
                    self.assertFalse(result["medians_base_stock"])
                else:
                    self.assertFalse(result["blockers"])
                    self.assertTrue(result["medians_base_stock"])

    def test_one_malformed_stream_withholds_medians(self):
        for field in ("video", "width"):
            with self.subTest(field=field):
                rows = self.rows[:-1] + [self.rows[-1].copy()]
                if field == "video":
                    del rows[-1]["video"]
                else:
                    # Equal to an integer in Python, but not an ffprobe dimension.
                    rows[-1]["video"] = dict(rows[-1]["video"], width=float(self.case[2]))
                result, = proof.screen(rows, [self.case], self.hashes, False)
                self.assertTrue(result["blockers"])
                self.assertFalse(result["medians_base_stock"])

    def test_wrong_frame_or_bytes(self):
        self.assertFalse(self.blockers())
        self.rows[-1]["file_sha256"] = "d" * 64
        self.assertIn("PIXEL_MATCH", self.blockers())
        self.rows[-1]["frames_sha256"].reverse()
        self.assertIn("DECODE_CHANGED", self.blockers())

    def test_bad_pair(self):
        self.rows[-1].update(max_rss_kib=101, size=501)
        self.assertCountEqual(self.blockers(), ["increased max_rss_kib", "increased size"])
        self.rows[-1].pop("host_delta")
        self.assertIn("INVALID_HOST_COUNTERS", self.blockers())
        self.rows.pop()
        self.assertIn("INCOMPLETE", self.blockers())

    def test_discrete_counters_and_identical_file_lengths(self):
        self.rows[-1]["max_rss_kib"] = 99.5
        self.assertIn("invalid max_rss_kib", self.blockers())
        self.rows[-1]["max_rss_kib"] = 99
        self.assertFalse(self.blockers())
        self.rows[-1]["size"] = 499
        self.assertIn("inconsistent file size", self.blockers())
        for row in self.rows:
            row["size"] = 499.5
        self.assertIn("invalid size", self.blockers())

    def test_one_invalid_sample_withholds_all_case_metrics(self):
        row = self.rows[-1]
        for fault in (dict(cpu_s=None), dict(size=0), dict(max_rss_kib=99.5),
                      dict(size=499), dict(size=501)):
            with self.subTest(fault=fault), patch.dict(row, fault):
                result, = proof.screen(self.rows, [self.case], self.hashes, False)
                self.assertTrue(result["blockers"])
                self.assertFalse(result["medians_base_stock"])
                self.assertEqual(result["evidence"], "no reportable pairs")

        # A real regression remains measurable even when it blocks the screen.
        row["max_rss_kib"] += 1
        result, = proof.screen(self.rows, [self.case], self.hashes, False)
        self.assertIn("increased max_rss_kib", result["blockers"])
        self.assertIn("process_s", result["medians_base_stock"])
        self.assertEqual(result["evidence"], "measured CPU pairs")

    def test_one_export_outlasting_its_process_blocks_the_case(self):
        # Parallel CPU time can exceed process elapsed time on a valid run.
        self.assertFalse(self.blockers())
        for row in self.rows[-2:]:
            with self.subTest(arm=row["binary"]):
                with patch.dict(row, wall_s=row["process_s"] + 0.01):
                    result, = proof.screen(self.rows, [self.case], self.hashes, False)
                    self.assertIn("INVALID_TIMING", result["blockers"])
                    self.assertFalse(result["medians_base_stock"])

    def test_invalid_cpu_or_slower_export(self):
        self.rows[-1]["cpu_s"] = float("nan")
        for row in self.rows[1::2]:
            row["wall_s"] *= 2
        self.assertCountEqual(self.blockers(), ["invalid cpu_s", "slower wall_s"])

    def test_swapped_binary(self):
        self.rows[-1]["sha256"] = self.hashes["base"]
        with self.assertRaisesRegex(ValueError, "binary"):
            self.blockers()

    def test_shared_switch_and_non_environment_controls(self):
        rows = [{"control": name} for name in (
            "EFFECTCRAFT_PREFETCH_ADMISSIONS", "EFFECTCRAFT_PREFETCH_ADMISSIONS",
            "EFFECTCRAFT_GOP_RAM", "sealed-track", "waste_guard")]
        self.assertEqual(proof.inventory_counts(rows),
                         dict(trials=5, distinct_controls=4, environment_switches=2))

    def test_missing_mac_counters_block_stock_screen(self):
        for row in self.rows:
            del row["host_delta"]
        result = proof.screen(self.rows, [self.case], self.hashes, True)
        self.assertIn("INVALID_MAC_COUNTERS", result[0]["blockers"])
        self.assertEqual(result[0]["evidence"], "no reportable pairs")

    def test_changed_guard_requires_review(self):
        old = {"EARLY_MATTE": ("compose.rs", 10, 'v == "1"')}
        new = {"EARLY_MATTE": ("compose.rs", 11, 'v != "1"')}
        with patch.object(proof, "guards", side_effect=[old, new]):
            with self.assertRaisesRegex(ValueError, "EARLY_MATTE"):
                proof.inventory("HEAD")
