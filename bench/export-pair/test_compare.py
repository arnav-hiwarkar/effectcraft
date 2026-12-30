"""Checks for false speedups caused by incomplete pairs or silent output changes."""
import argparse
from pathlib import Path
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch

from compare import aggregate, delivery_metrics, delivery_screen, summarize
from run import CPU_FIELDS, SWAP_FIELDS, SMOKE, add_suite_args, decode, host_snapshot, mac_usage, peak_kib, selected_cases


def frames(labels):
    return [label * 64 for label in labels]


class Pairs(unittest.TestCase):
    def setUp(self):
        self.case = SMOKE[0]
        self.base = dict(case=self.case, rep=0, threads=4, wall_s=1.0, process_s=1.2, max_rss_kib=100, video={"pix_fmt": "rgb24"},
                         frames_sha256=frames("abcd"), file_sha256="c" * 64, binary="base", sha256="a" * 64)
        self.head = dict(self.base, binary="stock", sha256="b" * 64, wall_s=0.01)

    def verdict(self, *rows):
        (result,) = summarize(rows, [self.case], "base", "stock", 1)
        return result[1:]

    def test_truncated_framehash_fails_capture(self):
        probe = '{"streams":[{"width":2,"height":2,"codec_name":"rawvideo","pix_fmt":"rgb24"}]}'
        with patch("run.subprocess.check_output", side_effect=[probe, "0, 0, 0, 1, 12, abc"]):
            with self.assertRaisesRegex(ValueError, "frame SHA-256"):
                decode("render.mov", (2, 2), "raw", False)

    def test_matching_malformed_digests_cannot_score(self):
        for changes in (dict(file_sha256=None), dict(file_sha256="a" * 63),
                        dict(frames_sha256="abcd"), dict(frames_sha256=frames("abcg"))):
            with self.subTest(changes=changes):
                rows = [dict(row, **changes) for row in (self.base, self.head)]
                self.assertEqual(self.verdict(*rows), ("INVALID_DIGEST", None))
        with self.assertRaisesRegex(ValueError, "binary SHA-256"):
            self.verdict(dict(self.base, sha256=None), self.head)

    def test_mac_counters(self):
        usage = SimpleNamespace(ru_maxrss=101377, ru_utime=.25, ru_stime=.125,
                                ru_minflt=1, ru_majflt=0, ru_nvcsw=2, ru_nivcsw=3)
        with patch("run.sys.platform", "linux"):
            self.assertEqual(peak_kib(usage), 101377)
            with self.assertRaises(ValueError):
                mac_usage(usage)
        with patch("run.sys.platform", "darwin"):
            self.assertEqual(peak_kib(usage), 100)
            counters = mac_usage(usage)
        rows = [self.base, self.head]
        result, = summarize(rows, [self.case], "base", "stock", 1, mac_counters=True)
        self.assertEqual(result[1], "INVALID_MAC_COUNTERS")
        base = dict(self.base, mac_usage=counters, cpu_s=.375)
        head = dict(self.head, mac_usage=counters, cpu_s=.375)
        self.assertEqual(self.verdict(base, head)[0], "FILE_MATCH")
        changed = dict(head, frames_sha256=frames("abdc"))
        self.assertEqual(self.verdict(base, changed), ("DECODE_CHANGED", None))
        self.assertEqual(self.verdict(base, self.head)[0], "INVALID_MAC_COUNTERS")
        for key, value in (("minor_faults", False), ("major_faults", -1),
                           ("max_rss_bytes", 1024), ("user_s", .5), ("system_s", float("nan"))):
            bad = dict(head, mac_usage={**counters, key: value})
            self.assertEqual(self.verdict(base, bad), ("INVALID_MAC_COUNTERS", None))

    def test_linux_counter_units_and_missing_fields(self):
        with tempfile.TemporaryDirectory() as tmp:
            proc = Path(tmp)
            (proc / "stat").write_text("cpu  20 1 2 70 1 1 2 3 10 1\ncpu0 1 2\n")
            (proc / "vmstat").write_text("pgfault 9\npswpin 4\npswpout 5\n")
            snapshot = host_snapshot(proc)
            self.assertEqual(sum(snapshot[k] for k in CPU_FIELDS), 100)
            self.assertEqual(snapshot["steal"], 3)
            self.assertEqual(snapshot["pswpout"], 5)
            (proc / "vmstat").write_text("pswpin 4\n")
            with self.assertRaises(ValueError):
                host_snapshot(proc)

    def test_host_screen_requires_complete_clean_pairs(self):
        clean = dict(dict.fromkeys(CPU_FIELDS + SWAP_FIELDS, 0), idle=97, steal=3)
        base = dict(self.base, host_delta=clean)
        head = dict(self.head, host_delta=clean)
        self.assertEqual(self.verdict(base, head)[0], "FILE_MATCH")
        self.assertEqual(self.verdict(base, self.head), ("INVALID_HOST_COUNTERS", None))
        strict = list(summarize([self.base, self.head], [self.case], "base", "stock", 1,
                                host_counters=True))
        self.assertEqual(strict[0][1], "INVALID_HOST_COUNTERS")
        for changes, reason in [
            (dict(steal=4), "STEAL"), (dict(pswpin=1), "SWAP"), (dict(pswpout=1), "SWAP"),
            (dict(iowait=-1), "INVALID_HOST_COUNTERS"), (dict(user=True), "INVALID_HOST_COUNTERS"),
            (dict(idle=0, steal=0), "NO_CPU_TICKS"),
        ]:
            with self.subTest(changes=changes):
                rows = [base, head, dict(base, rep=1),
                        dict(head, rep=1, host_delta=dict(clean, **changes))]
                verdicts = list(summarize(rows, [self.case], "base", "stock", 2))
                self.assertEqual(verdicts, [(self.case, reason, None)])
                self.assertFalse(aggregate(verdicts))
        self.assertEqual(self.verdict(base, dict(self.head, error="timeout")), ("INCOMPLETE", None))
        self.assertEqual(self.verdict(base, dict(self.head, frames_sha256=[])), ("DECODE_CHANGED", None))

    def test_changed_container_is_distinct_from_changed_picture(self):
        status, samples = self.verdict(self.base, dict(self.head, file_sha256="d" * 64))
        self.assertEqual(status, "PIXEL_MATCH")
        self.assertTrue(samples)
        for diff in (dict(frames_sha256=frames("abce")), dict(frames_sha256=frames("abc")),
                     dict(video={"pix_fmt": "argb"})):
            self.assertEqual(self.verdict(self.base, dict(self.head, **diff)), ("DECODE_CHANGED", None))

    def test_disappearing_motion_cannot_win_even_if_both_binaries_agree(self):
        rows = [dict(x, frames_sha256=frames("aaaa")) for x in (self.base, self.head)]
        self.assertEqual(self.verdict(*rows), ("STATIC_OUTPUT", None))

    def test_worst_case_and_equal_case_weight_survive_a_large_win(self):
        other = SMOKE[1]
        slow = dict(self.head, wall_s=4, max_rss_kib=50)
        rows = [(self.case, "FILE_MATCH", [[self.base], [self.head]]),
                (other, "PIXEL_MATCH", [[self.base], [slow]])]
        summary = aggregate(rows)
        self.assertAlmostEqual(summary["wall_s"][0], 5)
        self.assertEqual(summary["wall_s"][1:], (other, 0.25))
        self.assertEqual(summary["max_rss_kib"][1], self.case)
        self.assertFalse(aggregate(rows + [(SMOKE[2], "INCOMPLETE", None)]))

    def test_delivery_extension_covers_remaining_scenes_with_matching_controls(self):
        parser = argparse.ArgumentParser()
        add_suite_args(parser)
        original = selected_cases(parser.parse_args(["--delivery"]))
        extra = selected_cases(parser.parse_args(["--delivery-extra"]))
        encoded = selected_cases(parser.parse_args(["--delivery-extra", "--codecs-only"]))
        self.assertEqual({c[0] for c in extra}, {c[0] for c in SMOKE} - {c[0] for c in original})
        controls = [(scene, "raw", *window) for scene, _, *window in encoded]
        self.assertCountEqual(extra, controls + encoded)
        self.assertEqual(len(set(extra)), len(extra))
        for case in SMOKE:
            if case[1] == "raw" and case[0] in {c[0] for c in extra}:
                self.assertIn(case, controls)

    def test_delivery_keeps_slow_pair_and_size_spike_visible(self):
        base = [dict(self.base, size=100, process_s=t) for t in (1, 4, 8)]
        head = [dict(self.head, size=n, process_s=2) for n in (100, 120, 90)]
        before, after, low, high, growth = delivery_metrics([base, head])
        self.assertGreater(before, after)
        self.assertLess(low, 1)
        self.assertGreater(high, 1)
        self.assertAlmostEqual(growth, 1.2)
        head[1]["size"] = 0
        with self.assertRaises(ValueError):
            delivery_metrics([base, head])

    def test_delivery_screen_requires_matching_raw_and_every_pair(self):
        raw = self.case
        encoded = (raw[0], "h264", *raw[2:])
        base = [dict(self.base, size=100, process_s=11, max_rss_kib=k) for k in (100, 200, 100)]
        head = [dict(r, process_s=1) for r in base]
        delivery = (encoded, "PIXEL_MATCH", [base, head])

        def reasons(control):
            return dict(delivery_screen([delivery, control]))[encoded]

        self.assertFalse(reasons((raw, "FILE_MATCH", [base, head])))
        self.assertTrue(reasons(((*raw[:-1], raw[-1] + 1), "FILE_MATCH", [base, head])))
        self.assertIn("raw:DECODE_CHANGED", reasons((raw, "DECODE_CHANGED", None)))
        spike = [dict(head[0], max_rss_kib=110), *head[1:]]
        head[2] = dict(head[2], process_s=2, size=106)
        self.assertCountEqual(reasons((raw, "FILE_MATCH", [base, spike])),
                              ["raw:rss", "h264:speed", "h264:bytes"])

    def test_bad_metrics_cannot_improve_the_score(self):
        for changes in (dict(process_s=float("nan")), dict(max_rss_kib=-1), dict(threads=0)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.verdict(self.base, dict(self.head, **changes))

    def test_require_distinct_complete_process_pairs(self):
        self.assertEqual(self.verdict(self.base), ("INCOMPLETE", None))
        self.assertEqual(self.verdict(self.base, dict(self.head, error="timeout")), ("INCOMPLETE", None))
        for others in ([self.head, self.head], [dict(self.head, threads=2)], [dict(self.head, sha256="a" * 64)]):
            with self.assertRaises(ValueError):
                self.verdict(self.base, *others)


if __name__ == "__main__":
    unittest.main()
