"""Synthetic CLI receipts and picture identities for the repeat-export gate."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from repeat_shadow import shadow


class RepeatShadow(unittest.TestCase):
    def run_history(self, *, arm="repeat_edit", edit="axc", replay=None, hits=None, suffix=b"",
                    identity=False, same_key=False):
        # Model a whole-movie cache by project, including misses on bypass.
        cache = {}
        decoded = {}

        def export(cmd, **kwargs):
            movie = Path(cmd[cmd.index("--out") + 1])
            project = cmd[cmd.index("--project") + 1]
            pictures = "abc" if project == seed else edit
            reused = 0
            # A calibrated session can default to hardware with different bytes
            # and no software cache reuse, even with the CPU compositor.
            encoder = cmd[cmd.index("--video-encoder") + 1] if "--video-encoder" in cmd else "hardware"
            if encoder == "software" and "--disk-cache" in cmd:
                key = (cmd[cmd.index("--disk-cache") + 1], project)
                if key in cache:
                    pictures = cache[key]
                    reused = len(pictures)
                cache[key] = pictures
            if movie.stem == arm:
                if replay is not None:
                    pictures = replay
                if hits is not None:
                    reused = hits
            decoded[movie] = pictures
            movie.write_bytes(encoder.encode() + pictures.encode() + (suffix if movie.stem == arm else b""))
            timing = dict(frames=3)
            if reused:
                timing["reused_frames"] = reused
            return json.dumps(dict(rendered=[dict(comp="Main", timing=timing)]))

        def decode(movie, *_):
            return {"pix_fmt": "yuv420p"}, decoded[movie]

        with tempfile.TemporaryDirectory() as tmp:
            seed, revision = Path(tmp) / "seed", Path(tmp) / "revision"
            seed.write_bytes(b"original")
            revision.write_bytes(b"original" if same_key else b"edited")
            with patch("repeat_shadow.subprocess.check_output", export), patch("repeat_shadow.decode", decode):
                return shadow("cli", seed, revision, "Main", (64, 48), 3, identity_shadow=identity)

    def test_predictions_never_drive_reuse(self):
        control = self.run_history()
        self.assertNotIn("identity_shadow", control)
        audit = self.run_history(identity=True)
        self.assertEqual(audit["identity_shadow"], {"match": 2, "decline": 2, "mismatch": 0})
        for label, row in audit["rows"].items():
            if label in ("seed", "edit"):
                self.assertEqual(row.pop("identity"), "decline")
            elif label in ("repeat", "repeat_edit"):
                self.assertEqual(row.pop("identity"), "match")
        self.assertEqual(audit["rows"], control["rows"])

    def test_false_prediction_fails_even_when_cli_correctly_misses(self):
        # Same project bytes but changed pictures (e.g. replaced source media).
        with self.assertRaisesRegex(ValueError, 'edit prior prediction: first mismatch at frame 1.*"mismatch": 1'):
            self.run_history(identity=True, same_key=True)

    def test_stale_frame_overrides_decline_or_match(self):
        for arm in ("edit", "repeat_edit"):
            with self.subTest(arm=arm), self.assertRaisesRegex(ValueError, f'{arm}: first mismatch at frame 1.*"mismatch": 1'):
                self.run_history(identity=True, arm=arm, replay="abc", hits=3)

    def test_repeat_must_hit_and_a_picture_edit_must_be_visible(self):
        self.assertEqual(self.run_history()["changed_frames"], 1)
        with self.assertRaisesRegex(ValueError, "repeat_edit: .*reuse"):
            self.run_history(hits=0)
        with self.assertRaisesRegex(ValueError, "^edit: .*reuse"):
            self.run_history(arm="edit", hits=1)
        with self.assertRaisesRegex(ValueError, "no visible"):
            self.run_history(edit="abc")

    def test_one_stale_interior_picture_is_localized(self):
        for arm in ("edit", "repeat_edit"):
            with self.subTest(arm=arm), self.assertRaisesRegex(ValueError, f"^{arm}: first mismatch at frame 1"):
                self.run_history(arm=arm, replay="abc", hits=3)

    def test_incomplete_and_byte_only_failures_count_as_mismatches(self):
        for change in (dict(replay="ax"), dict(suffix=b"changed")):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, '"mismatch": 1'):
                self.run_history(identity=True, **change)

    def test_truncation_and_container_only_changes_both_fail(self):
        with self.assertRaisesRegex(ValueError, "incomplete decode"):
            self.run_history(replay="ax")
        with self.assertRaisesRegex(ValueError, "movie bytes changed"):
            self.run_history(suffix=b"changed")


if __name__ == "__main__":
    unittest.main()
