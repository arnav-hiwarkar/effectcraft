import tempfile
import unittest
from unittest.mock import patch
from pathlib import Path

from avc_cuts import (ALIGNED, TRIMMED, FPS, GROUPS, admit, census, deliver, digest, eligibility,
                      screen_corpus)


class AvcCutsTest(unittest.TestCase):
    def test_adjacent_partial_shots_are_not_a_donor(self):
        self.assertEqual(census([(0, 1), (1, FPS)])["copied"], 0)
        self.assertEqual(census([(1, 3 * FPS - 1)])["copied"], FPS)
        self.assertEqual(census([(FPS, 2 * FPS), (0, FPS)])["copied"], 2 * FPS)

    def test_matching_dimensions_do_not_authorize_a_changed_picture(self):
        entry = dict(width=960, height=540, color_space="bt709", extradata_hash="original")
        for change in (dict(color_space="bt2020nc"), dict(extradata_hash="changed")):
            with self.assertRaisesRegex(ValueError, "description"):
                admit(entry, entry | change)
        with self.assertRaisesRegex(ValueError, "transform"):
            deliver(Path("."), "copy", ALIGNED, entry, None, transform="hflip")

    def test_replacement_declines_before_any_mux_or_bridge(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            source = work / "source.mp4"
            source.write_bytes(b"before")
            original = digest(source)
            source.write_bytes(b"after!")
            for spans in (ALIGNED, TRIMMED):
                with self.assertRaisesRegex(ValueError, "source changed"):
                    deliver(work, "copy", spans, {}, original)
                self.assertEqual(list(work.iterdir()), [source])

    def test_intact_interior_does_not_authorize_an_unsupported_edit(self):
        for spans, reason in (([(0, 60), (90, 151)], "refuse_tail"),
                              ([(0, 60), (98, 120)], "refuse_no_group")):
            self.assertGreater(eligibility(spans)["intact"], 0)
            with self.assertRaisesRegex(ValueError, reason):
                deliver(Path("."), "copy", spans, {}, None)

    def test_multiple_partial_heads_are_experimental(self):
        shots = [(1, 90), (122, 180)]
        self.assertEqual(eligibility(shots)["route"], "experimental_bridge")
        self.assertEqual(eligibility(shots)["intact"], 3 * FPS)

    def test_phase_sweep_times_only_exact_whole_edits(self):
        def measure(work, spans, *args):
            self.assertTrue(all(a % FPS == b % FPS == 0 for a, b in spans))
            return dict(pairs=[dict(verified_copied=sum(b - a for a, b in spans))])

        with patch("avc_cuts.screen", side_effect=measure) as timed:
            report = screen_corpus(None, None, None, None, None)
        rows = report["jobs"].values()
        exact = []
        for row in rows:
            # Enumerate whole groups per shot, counting repeated footage each time.
            groups = sum(a <= start and start + FPS <= b for a, b in row["spans"]
                         for start in range(0, GROUPS * FPS, FPS))
            self.assertEqual(row["intact"], groups * FPS)
            if groups * FPS == row["total"]:
                exact.append(row)
                self.assertIn("pairs", row)
            else:
                self.assertNotIn("pairs", row)
        self.assertGreater(len(exact), 0)
        self.assertEqual(timed.call_count, len(exact))
        self.assertEqual(report["admitted_frames"], sum(r["total"] for r in exact))
        self.assertEqual(report["total_frames"], sum(r["total"] for r in rows))
        self.assertLess(report["admitted_frames"], report["intact_frames"])
        self.assertTrue(any(r["route"] == "refuse_bridge_quality" and r["intact"]
                            for r in rows))
