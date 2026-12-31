"""Synthetic CLI receipts and picture identities for the repeat-export gate."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from repeat_shadow import digest, shadow
from run import decode as decode_movie


class RepeatShadow(unittest.TestCase):
    def run_history(self, *, watch_media=(), replace_media=None,
                    arm="repeat_edit", edit="axc", replay=None, hits=None, suffix=b"",
                    copy_seed=False, content_only=False, identity=False, same_key=False, audit=False, damage=None,
                    same_path=False, path_only=False, undo_redo=False,
                    preserve_mtime=False, metadata_only=False, edited_bytes=b"edited",
                    switch_comp=None, omit_comp=False, drift=None, extra_stream=None):
        # Model a whole-movie cache by project, including misses on bypass.
        cache = {}
        pending = {}
        decoded = set()
        replacements = {}

        def export(cmd, **kwargs):
            if drift == "between":
                self.assertEqual(binary.read_bytes(), b"build A", "launched a changed CLI")
            movie = Path(cmd[cmd.index("--out") + 1])
            project = cmd[cmd.index("--project") + 1]
            original = project == seed if same_key else project.read_bytes() == b"original"
            selected = cmd[cmd.index("--comp") + 1]
            if switch_comp is not None:
                original = selected == "Main"
            pictures = "abc" if original else edit
            reused = 0
            # A calibrated session can default to hardware with different bytes
            # and no software cache reuse, even with the CPU compositor.
            encoder = cmd[cmd.index("--video-encoder") + 1] if "--video-encoder" in cmd else "hardware"
            if encoder == "software" and "--disk-cache" in cmd:
                key = (cmd[cmd.index("--disk-cache") + 1], project if path_only else (project, digest(project)))
                if content_only:
                    key = digest(project)
                if metadata_only:
                    stat = project.stat()
                    key = (project, stat.st_size, stat.st_mtime_ns)
                if not omit_comp:
                    key = (key, selected)
                if key in cache:
                    pictures = cache[key]
                    reused = len(pictures)
                cache[key] = pictures
            if drift == "revision" and movie.stem == "undo":
                revision.write_bytes(b"edited again")
            if movie.stem == arm:
                if drift == "binary":
                    Path(cmd[0]).write_bytes(b"build B")
                if drift == "missing_binary":
                    Path(cmd[0]).unlink()
                if drift == "project":
                    # The CLI already read this version and returns correct old bytes.
                    project.write_bytes(b"changed!")
                if replay is not None:
                    pictures = replay
                if hits is not None:
                    reused = hits
            if movie.stem == arm and replace_media:
                replace_media()
            pending[movie] = pictures
            movie.write_bytes(encoder.encode() + pictures.encode() + (suffix if movie.stem == arm else b""))
            if drift == "movie" and movie.stem == arm:
                # Different container bytes, same decoded pictures.
                replacements[movie] = movie.read_bytes()
                movie.write_bytes(b"X" + replacements[movie][1:])
            timing = dict(frames=3)
            if reused:
                timing["reused_frames"] = reused
            return json.dumps(dict(rendered=[dict(comp=selected, timing=timing)]))

        def decode(movie, *args, **kwargs):
            pictures = pending.pop(movie)
            if movie in replacements:
                movie.write_bytes(replacements[movie])
            decoded.add(movie)
            if extra_stream is not None and arm in ("all", movie.stem):
                video = dict(codec_type="video", codec_name="h264", pix_fmt="yuv420p", width=64, height=48)

                def probe(cmd, **options):
                    if cmd[0] == "ffprobe":
                        streams = [video] if "-select_streams" in cmd else [video, extra_stream]
                        return json.dumps(dict(streams=streams))
                    return "\n".join(f"{ord(c):064x}" for c in pictures)

                with patch("run.subprocess.check_output", probe):
                    return decode_movie(movie, *args, **kwargs)

            return {"pix_fmt": "yuv420p"}, pictures

        def read_digest(path):
            value = digest(path)
            if drift == "between" and path == seed and decoded:
                # The fresh export has completed its final input checks.
                binary.write_bytes(b"build B")
            # Simulate loss or replacement immediately after recording the seal.
            if damage and path in decoded and path.name == "seed.mp4":
                damage(path)
            return value

        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "cli"
            binary.write_bytes(b"build A")
            seed, revision = Path(tmp) / "seed", Path(tmp) / "revision"
            seed.write_bytes(b"original")
            revision.write_bytes(b"original" if same_key else edited_bytes)
            with (patch("repeat_shadow.subprocess.check_output", export),
                  patch("repeat_shadow.decode", decode), patch("repeat_shadow.digest", read_digest)):
                report = shadow(binary, seed, None if switch_comp is not None else revision, "Main", (64, 48), 3,
                                watch_media=watch_media,
                                copy_seed=copy_seed, identity_shadow=identity, sealed_track_audit=audit,
                                same_path_edit=same_path, switch_comp=switch_comp,
                                undo_redo=undo_redo, preserve_mtime=preserve_mtime)
            self.assertEqual(seed.read_bytes(), b"original")
            return report

    def test_silent_history_rejects_audio_even_on_matching_exports(self):
        with self.assertRaisesRegex(ValueError, "original.*audio stream"):
            self.run_history(arm="all", extra_stream=dict(codec_type="audio", codec_name="aac"))
        with self.assertRaisesRegex(ValueError, "repeat_edit.*stream type"):
            self.run_history(extra_stream={})

    def test_rebuilt_cli_invalidates_matching_exports(self):
        for arm in ("original", "seed", "repeat", "fresh", "edit", "repeat_edit"):
            with self.subTest(arm=arm):
                with self.assertRaisesRegex(ValueError, f"{arm}: CLI binary changed"):
                    self.run_history(identity=True, arm=arm, drift="binary")

        with self.assertRaisesRegex(ValueError, "repeat_edit: CLI binary unreadable"):
            self.run_history(identity=True, drift="missing_binary")
        with self.assertRaisesRegex(ValueError, "seed: CLI binary changed"):
            self.run_history(audit=True, drift="between")

    def test_watched_media_drift_invalidates_even_matching_movies(self):
        with tempfile.TemporaryDirectory() as tmp:
            first, second = Path(tmp) / "one", Path(tmp) / "two"
            first.write_bytes(b"fixed")
            second.write_bytes(b"before")
            files = [first, second]
            report = self.run_history(watch_media=files)
            self.assertEqual(report["watched_media"], 2)
            self.assertEqual(report["sealed_track_audit"]["eligible"], 2)
            for arm in ("original", "seed", "repeat", "fresh", "edit", "repeat_edit"):
                with self.subTest(arm=arm):
                    second.write_bytes(b"before")
                    with self.assertRaisesRegex(ValueError, f"{arm}: watched media changed"):
                        self.run_history(watch_media=files, arm=arm,
                                         replace_media=lambda: second.write_bytes(b"after!"))
            with self.assertRaisesRegex(ValueError, "repeat_edit: watched media unreadable"):
                self.run_history(watch_media=files, replace_media=second.unlink)

    def test_composition_switch_exposes_project_only_cache(self):
        self.run_history(same_path=True, omit_comp=True)
        report = self.run_history(switch_comp="Alternate")
        self.assertEqual(report["rows"]["edit"]["seal"], "comp_changed")
        self.assertEqual(report["sealed_track_audit"]["comp_changed"], 1)
        self.assertEqual(report["identity_shadow"], dict(match=2, decline=2, mismatch=0))
        with self.assertRaisesRegex(ValueError, 'edit: first mismatch at frame 1.*"comp_changed": 1'):
            self.run_history(switch_comp="Alternate", omit_comp=True)

    def test_switch_requires_distinct_visible_compositions_without_project_edits(self):
        with self.assertRaisesRegex(ValueError, "different composition"):
            self.run_history(switch_comp="Main")
        with self.assertRaisesRegex(ValueError, "no visible"):
            self.run_history(switch_comp="Alternate", edit="abc")
        with self.assertRaisesRegex(ValueError, "without overwrite"):
            self.run_history(switch_comp="Alternate", undo_redo=True)

    def test_switch_rejects_project_drift(self):
        with patch("repeat_shadow.digest", side_effect=[b"before", b"after"]):
            # Stop before launching the CLI if even the first control has drifted.
            with self.assertRaisesRegex(ValueError, "project changed during composition switch"):
                shadow("cli", Path("seed"), None, "Main", (64, 48), 3, switch_comp="Alternate")

    def test_project_edit_during_render_invalidates_shadow_evidence(self):
        for arm, options in (("fresh", dict(identity=True)),
                             ("repeat_edit", dict(switch_comp="Alternate")),
                             ("redo", dict(undo_redo=True))):
            with self.subTest(arm=arm), self.assertRaisesRegex(ValueError, f"{arm}: project changed"):
                self.run_history(arm=arm, drift="project", **options)

    def test_redo_requires_the_validated_revision_even_if_pictures_match(self):
        # Edit the source during undo, before it is staged again for redo.
        with self.assertRaisesRegex(ValueError, "redo: project changed since fresh export"):
            self.run_history(undo_redo=True, arm="redo", drift="revision", hits=3)

    def test_same_path_edit_invalidates_then_reseals(self):
        control = self.run_history(audit=True)
        self.assertNotIn("same_path_edit", control)
        report = self.run_history(same_path=True)
        self.assertTrue(report.pop("same_path_edit"))
        self.assertEqual(report, control)

    def test_equal_size_and_mtime_expose_stale_metadata_hit(self):
        options = dict(preserve_mtime=True, edited_bytes=b"modified")
        report = self.run_history(**options, undo_redo=True)
        self.assertTrue(report.pop("preserve_mtime"))
        self.assertEqual(report, self.run_history(undo_redo=True))
        with self.assertRaisesRegex(ValueError, 'edit: first mismatch at frame 1.*"project_changed": 1'):
            self.run_history(**options, metadata_only=True)

    def test_metadata_probe_rejects_unequal_sizes(self):
        with self.assertRaisesRegex(ValueError, "fresh: project size or mtime differs"):
            self.run_history(preserve_mtime=True)

    def test_metadata_probe_rejects_timestamp_drift(self):
        import os
        utime = os.utime

        def drift(path, *, ns):
            utime(path, ns=(ns[0], ns[1] - 2_000_000_000))

        with patch("repeat_shadow.os.utime", drift), self.assertRaisesRegex(
                ValueError, "fresh: project size or mtime differs"):
            self.run_history(preserve_mtime=True, edited_bytes=b"modified")

    def test_restored_versions_hit_despite_prior_key_declines(self):
        report = self.run_history(undo_redo=True)
        self.assertTrue(report["same_path_edit"])
        self.assertEqual(report["sealed_track_audit"]["project_changed"], 3)
        self.assertEqual(report["identity_shadow"], dict(match=2, decline=4, mismatch=0))
        rows = report["rows"]
        for arm, control in [("undo", "original"), ("redo", "fresh")]:
            self.assertEqual(rows[arm]["sha256"], rows[control]["sha256"])
            self.assertEqual(rows[arm]["reused_frames"], report["frames"])

    def test_restoration_rejects_previous_version_byte_drift_and_misses(self):
        for arm, stale in [("undo", "axc"), ("redo", "abc")]:
            for change, failure in [(dict(replay=stale), "first mismatch at frame 1"),
                                    (dict(suffix=b"changed"), "movie bytes changed"),
                                    (dict(hits=0), "unexpected reuse")]:
                with self.subTest(arm=arm, change=change), self.assertRaisesRegex(
                        ValueError, f"^{arm}: {failure}"):
                    self.run_history(undo_redo=True, arm=arm, **change)

    def test_path_only_cache_passes_split_paths_but_fails_after_overwrite(self):
        self.run_history(audit=True, path_only=True)
        with self.assertRaisesRegex(ValueError, 'edit: first mismatch at frame 1.*"project_changed": 1'):
            self.run_history(same_path=True, path_only=True)

    def test_seal_declines_edit_then_accepts_validated_revision(self):
        control = self.run_history(identity=True)
        self.assertNotIn("sealed_track_audit", control)
        audit = self.run_history(audit=True)
        self.assertEqual(audit.pop("sealed_track_audit"), dict(
            eligible=2, no_prior=1, project_changed=1, unreadable=0, bytes_changed=0))
        for label, reason in zip(("seed", "repeat", "edit", "repeat_edit"),
                                 ("no_prior", "eligible", "project_changed", "eligible"), strict=True):
            self.assertEqual(audit["rows"][label].pop("seal"), reason)
        self.assertEqual(audit, control)

    def test_movie_replaced_during_decode_cannot_pass_as_byte_identical(self):
        for arm in ("original", "seed", "repeat", "fresh", "edit", "repeat_edit"):
            with self.subTest(arm=arm):
                with self.assertRaisesRegex(ValueError, f"{arm}: movie changed during decode"):
                    self.run_history(audit=True, arm=arm, drift="movie")

    def test_damaged_prior_declines_despite_matching_project(self):
        for reason, damage in [("unreadable", Path.unlink),
                               ("bytes_changed", lambda movie: movie.write_bytes(b"other"))]:
            with self.subTest(reason=reason):
                audit = self.run_history(audit=True, damage=damage)
                self.assertEqual(audit["rows"]["repeat"]["seal"], reason)
                self.assertEqual(audit["sealed_track_audit"][reason], 1)
                self.assertEqual(audit["sealed_track_audit"]["eligible"], 1)

    def test_seal_never_excuses_a_wrong_frame_after_cache_fill(self):
        for same_key, counter in [(False, '"project_changed": 1'), (True, '"eligible": 2')]:
            with self.subTest(same_key=same_key), self.assertRaisesRegex(
                    ValueError, f"edit.*first mismatch at frame 1.*sealed_track_audit=.*{counter}"):
                self.run_history(audit=True, same_key=same_key, arm="edit",
                                 replay=None if same_key else "abc")

    def test_copy_requires_hits_across_paths(self):
        self.run_history(audit=True)  # A path-sensitive cache passes the ordinary edit.
        with self.assertRaisesRegex(ValueError, "copy: unexpected reuse"):
            self.run_history(copy_seed=True)
        report = self.run_history(copy_seed=True, content_only=True, audit=True)
        copied = report["rows"]["copy"]
        self.assertEqual(copied["reused_frames"], report["frames"])
        self.assertEqual(copied["identity"], "match")
        self.assertEqual(copied["seal"], "eligible")
        self.assertEqual(copied["sha256"], report["rows"]["original"]["sha256"])

    def test_copy_rejects_changed_project_even_with_identical_output(self):
        def corrupt(source, dest):
            dest.write_bytes(source.read_bytes() + b" ")

        with patch("repeat_shadow.shutil.copy2", corrupt), self.assertRaisesRegex(
                ValueError, "seed copy differs"):
            self.run_history(copy_seed=True, content_only=True)

    def test_copy_checks_both_fresh_and_cached_movies(self):
        for arm in ("fresh_copy", "copy"):
            for change, failure in [(dict(replay="axc"), "first mismatch at frame 1"),
                                    (dict(suffix=b"changed"), "movie bytes changed")]:
                with self.subTest(arm=arm, change=change), self.assertRaisesRegex(
                        ValueError, f"^{arm}: {failure}"):
                    self.run_history(copy_seed=True, content_only=True, arm=arm, **change)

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
