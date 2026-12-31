"""Exercise the real paired loop, JSON reader, verdict and exit code without a Rust build."""
import contextlib
import hashlib
import io
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import ci_gate
import matrix_evidence
import replay_probe as replay
from ci_gate import census
from corpus import FRAMES, expected_plan
from corpus_report import read
import expression_scenes


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def clean_receipt(plan, path):
    scene = plan["scene"]
    kind = ("blur" if scene in expression_scenes.BLURRED else
            "adjusted" if scene in expression_scenes.ADJUSTMENTS else "sharp")
    return dict(decoded=digest(kind), pcm_sha256=digest("audio"),
                alpha_range=[0, 120], first_frame_luma_levels=512,
                sample_frames=list(expression_scenes.SAMPLES), sample_widths=[60, 90, 120, 60])


class GateTest(unittest.TestCase):
    @contextlib.contextmanager
    def stock_builds(self, left, right):
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            Path("dist").mkdir()
            Path("bench").mkdir()
            Path("bench/gate.rev").write_text("gate")
            for side in ("base", "head"):
                path = Path("dist") / side
                path.write_text(side)
                path.with_suffix(".sha256").write_text(f"{digest(side)}  {path}\n")
                path.with_suffix(".rev").write_text(side)
                path.with_suffix(".run").write_text("1.2")
            base, head = Path("cli-base"), Path("cli-repeat")
            base.symlink_to(Path("dist") / left)
            head.symlink_to(Path("dist") / right)
            with (
                patch.dict(os.environ, BASE_SHA="base", GITHUB_SHA="head", GITHUB_RUN_ID="1",
                           GITHUB_RUN_ATTEMPT="2", GENERATOR="gen", CENSUS="census"),
                patch.multiple(census, BASE=base, HEAD=head, REPORT=Path("report"), export=census.export),
                patch.object(census, "invoke") as invoke,
            ):
                yield invoke

    def test_stock_preflight_rejects_swapped_or_collapsed_aliases_before_execution(self):
        for left, right in (("head", "base"), ("base", "base"), ("head", "head")):
            with self.subTest(left=left, right=right), self.stock_builds(left, right) as invoke:
                with self.assertRaisesRegex(ValueError, "wrong .* binary"):
                    ci_gate.prepare_run()
                invoke.assert_not_called()
                self.assertFalse(Path("report/manifest.json").exists())

    def test_stock_build_outputs_cannot_alias_each_other_even_with_matching_receipts(self):
        with self.stock_builds("base", "head") as invoke:
            Path("dist/head").unlink()
            Path("dist/head").hardlink_to("dist/base")
            Path("dist/head.sha256").write_text(digest("base"))
            with self.assertRaisesRegex(ValueError, "same file"):
                ci_gate.prepare_run()
            invoke.assert_not_called()

    def test_stock_and_same_head_profiles_reject_stale_build_digests(self):
        for profile, side in ((None, "head"), (None, "base"), ("holds", "head"), ("replay", "head")):
            with self.subTest(profile=profile, side=side), self.stock_builds(
                    "head" if profile else "base", "head") as invoke:
                if profile:
                    Path("report").mkdir()
                (Path("dist") / side).write_text("different executable")
                with self.assertRaisesRegex(ValueError, "stock digest changed"):
                    ci_gate.prepare_run(profile, ci_gate.hold_environment if profile else None)
                invoke.assert_not_called()

    def test_stock_aliases_allow_equal_build_bytes_and_intentional_same_head(self):
        with self.stock_builds("base", "head"):
            Path("dist/base").write_text("head")
            Path("dist/base.sha256").write_text(digest("head"))
            ci_gate.prepare_run()
            manifest = read(Path("report/manifest.json"))
            self.assertEqual(manifest["base"]["sha256"], manifest["head"]["sha256"])
            self.assertNotEqual(manifest["base"]["revision"], manifest["head"]["revision"])
        with self.stock_builds("head", "head"):
            Path("report").mkdir()
            ci_gate.prepare_run("holds", ci_gate.hold_environment)
            manifest = read(Path("report/holds/manifest.json"))
            self.assertNotEqual(manifest["base"]["switches"], manifest["head"]["switches"])

    def test_four_binary_receipts_bind_order_and_attempt(self):
        import json
        from build_patched_cli import STACK, DIGEST, PIN
        from codec_matrix import inputs

        revisions = dict(base="older", head="newer")
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            for side, rev in revisions.items():
                stock = dist / side
                stock.write_text(side)
                stock.with_suffix(".sha256").write_text(digest(side))
                stock.with_suffix(".rev").write_text(rev)
                stock.with_suffix(".run").write_text("1.2")
                path = dist / (side + "-stack")
                path.mkdir()
                (path / "effectcraft-cli").write_text(path.name)
                patches = [dict(name=p.name, sha256=d) for p, d in STACK]
                receipt = dict(compiled=True, head=rev, codec_rev=PIN, patch_sha256=DIGEST,
                               attempt="1.2", cli_sha256=digest(path.name), patches=patches)
                (path / "receipt.json").write_text(json.dumps(receipt))
            self.assertEqual(inputs(dist, revisions, "1.2")["base-stack"]["revision"], "older")
            for invalid in (dict(patches=patches[::-1]), dict(patches=patches[:1]), dict(attempt="1.1")):
                (path / "receipt.json").write_text(json.dumps(receipt | invalid))
                with self.subTest(change=invalid), self.assertRaises(ValueError):
                    inputs(dist, revisions, "1.2")

    def test_elimination_preserves_overlapping_stages_and_process_overhead(self):
        timing = dict(wall_seconds=9, render_seconds=6, encode_seconds=8, audio_seconds=2, write_seconds=1)
        row = {"plain": dict(ns=10_000_000_000, timing=timing)}
        model = ci_gate.elimination_model([row])
        self.assertAlmostEqual(model["remove_render"], 10 / 9)
        self.assertAlmostEqual(model["remove_encode"], 10 / 7)
        self.assertAlmostEqual(model["remove_both"], 10 / 3)
        for change in (dict(encode_seconds=None), dict(render_seconds=10), dict(wall_seconds=11),
                       dict(encode_write_seconds=2), dict(encode_seconds=float("nan"))):
            invalid = {"plain": dict(row["plain"], timing=timing | change)}
            self.assertIsNone(ci_gate.elimination_model([row, invalid, row]))

    def test_rejects_swapped_or_uncompiled_encoder_measurement(self):
        from build_patched_cli import DIGEST, PIN
        stock, patched = digest("stock"), digest("patched")
        receipt = dict(compiled=True, head="same", codec_rev=PIN, patch_sha256=DIGEST, cli_sha256=patched)
        ci_gate.verify_codec(receipt, "same", stock, patched)
        for change in (dict(compiled=False), dict(head="older"), dict(codec_rev="other"),
                       dict(patch_sha256=digest("other")), dict(cli_sha256=stock)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                ci_gate.verify_codec(receipt | change, "same", stock, patched)
        with self.assertRaises(ValueError):
            ci_gate.verify_codec(receipt, "same", patched, patched)

    def test_cpu_counts_per_export_exclude_previous_children_and_separate_wall_time(self):
        from types import SimpleNamespace

        def export(plan, root, side):
            return dict(ns=2_000_000_000, timing={"frames": 20})

        # The two exports have identical elapsed time. The baseline uses two
        # cores, the candidate uses one, and unrelated work runs between them.
        readings = [SimpleNamespace(ru_utime=u, ru_stime=s)
                    for u, s in [(10, 4), (13, 5), (30, 15), (31, 16)]]
        measure = ci_gate.with_cpu_usage(export)
        with patch("resource.getrusage", side_effect=readings):
            row = {side: measure(None, None, side) for side in census.SIDES}
        work = ci_gate.cpu_cost([row])
        self.assertEqual(work["base"]["cores"], 2 * work["plain"]["cores"])
        self.assertAlmostEqual(work["base"]["ms_per_frame"], 200)
        self.assertAlmostEqual(work["ratio"], 2)
        del row["plain"]["child_cpu_ns"]
        self.assertIsNone(ci_gate.cpu_cost([row]))

    def test_single_patch_profile_rejects_stack_stale_attempt_and_swapped_stock(self):
        import json
        from build_patched_cli import DIGEST, PIN, STACK

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            stock, patched = Path("dist/head"), Path("dist/codec/effectcraft-cli")
            patched.parent.mkdir(parents=True)
            stock.write_text("stock")
            patched.write_text("patched")
            stock.with_suffix(".sha256").write_text(digest("stock"))
            stock.with_suffix(".rev").write_text("same")
            stock.with_suffix(".run").write_text("1.2")
            Path("bench").mkdir()
            Path("bench/gate.rev").write_text("gate")
            Path("report").mkdir()
            patches = [dict(name=p.name, sha256=d) for p, d in STACK]
            receipt = dict(compiled=True, head="same", codec_rev=PIN, patch_sha256=DIGEST,
                           cli_sha256=digest("patched"), patches=patches[:1], attempt="1.2")
            with patch.dict(os.environ, GITHUB_SHA="same", GITHUB_RUN_ID="1", GITHUB_RUN_ATTEMPT="2",
                            GENERATOR="gen", CENSUS="census"), patch.multiple(
                    census, BASE=stock, HEAD=patched, REPORT=Path("report"), invoke=lambda *_: None,
                    save=lambda *_: None):
                for change in (dict(patches=patches), dict(attempt="1.1"), {}):
                    Path("dist/codec/receipt.json").write_text(json.dumps(receipt | change))
                    if not change:
                        stock.write_text("other")
                    with self.subTest(change=change), self.assertRaises(ValueError):
                        ci_gate.prepare_run("codec")
                    Path("report/codec").rmdir()
                stock.write_text("stock")
                ci_gate.prepare_run("codec")

    def test_hold_profile_isolated_even_after_export_failure(self):
        def inspect(plan, root, side):
            self.assertEqual(os.environ["EFFECTCRAFT_TESSERA_SINK"], "0")
            self.assertEqual(os.environ["EFFECTCRAFT_TESSERA_HOLDS"],
                             "1" if side == "plain" else "0")
            self.assertEqual(os.environ["EFFECTCRAFT_TESSERA_CARD_HOLDS"],
                             os.environ["EFFECTCRAFT_TESSERA_HOLDS"])
            if side == "plain":
                raise RuntimeError("export failed")
            return {}

        measure = ci_gate.with_switches(inspect, ci_gate.hold_environment)
        with patch.dict(os.environ, {"EFFECTCRAFT_TESSERA_SINK": "1"}, clear=True):
            original = dict(os.environ)
            with self.assertRaises(RuntimeError):
                measure(None, None, "plain")
            self.assertEqual(dict(os.environ), original)
            row = measure(None, None, "base")
            self.assertEqual(row["switches"], ci_gate.hold_environment("base"))
            self.assertEqual(dict(os.environ), original)

    def trial(self, change, *, plan_for=expected_plan, receipt_for=None, holds_profile=False, capture=None):
        # Use the pinned producer, substituting only the expensive subprocesses.
        sources = {name + ".ecproj": digest(name) for name in FRAMES}
        sources.update({"scene.mp4": digest("audio"), "photo.png": digest("photo")})
        count = {}

        def export(plan, root, side):
            scene = plan["scene"]
            key = (scene, side)
            i = count[key] = count.get(key, 0) + 1
            row = dict(ns=100_000 + i * 100, kib=1000, bytes=500, digest=digest(scene + "out"),
                       cache=0, timing=dict(frames=plan["frames"],
                                            encoder="built-in software encoder (not a hardware encoder)",
                                            renderer="Software Rendering (CPU)"))
            change(scene, side, i, row)
            return row

        with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
            stack.enter_context(patch.multiple(census, REPORT=Path(tmp), plan_for=plan_for,
                                               inputs=lambda: sources,
                                               export=ci_gate.with_switches(export, ci_gate.hold_environment) if holds_profile else export,
                                               check_output=receipt_for or clean_receipt))
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            stack.enter_context(contextlib.redirect_stderr(io.StringIO()))
            code = ci_gate.run(holds_profile)
            if capture is not None:
                capture.update({p.stem: read(p) for p in Path(tmp).glob("*.json")})
            return code, read(Path(tmp) / "gate.json")

    def test_picture_verdict_blocks_shared_corruption_and_missing_evidence(self):
        for damaged in ("rig", "rigmattemb", "rigunion", "collapsed", "missing"):
            def receipt(plan, path):
                row = clean_receipt(plan, path)
                if damaged == "collapsed" or plan["scene"] == damaged:
                    row["decoded"] = digest("wrong")
                if damaged == "missing" and plan["scene"] == "rig":
                    del row["decoded"]
                return row

            with self.subTest(damaged=damaged):
                code, report = self.trial(lambda *_: None, receipt_for=receipt)
                if damaged == "missing":
                    self.assertEqual((code, report["status"]), (2, "INCOMPLETE"))
                    self.assertIn("rig", report["errors"])
                else:
                    self.assertEqual((code, report["status"]), (1, "HOLD"))
                    self.assertIn("rigsharp" if damaged == "collapsed" else damaged, report["held"])

    def test_reconcile_rechecks_pictures_even_when_all_summaries_say_pass(self):
        from copy import deepcopy
        from codec_matrix import PAIRS

        files = {}
        code, report = self.trial(lambda *_: None, capture=files)
        self.assertEqual((code, report["status"]), (0, "PASS"))

        def load(path):
            if path.stem == "manifest":
                return {}
            data = deepcopy(files[path.stem])
            name = path.parent.name
            if name:
                attempt = digest(name)[:32]
                if path.stem == "gate":
                    data.update(attempt=attempt, comparison=" vs ".join(PAIRS[name]))
                else:
                    for pair in data["rows"]:
                        for row in pair.values():
                            row["launch"][0] = attempt
            return data

        def reconcile():
            with patch.object(matrix_evidence, "provenance", return_value="1.1"):
                return matrix_evidence.reconcile(Path("."), ci_gate, PAIRS, load, "base", "head")

        self.assertEqual(reconcile()["status"], "PASS")
        # Leave gate.json and all timing scores intact across all contrasts.
        for receipt in files["rigunion"]["checks"].values():
            receipt["decoded"] = digest("lost adjustment")
        result = reconcile()
        self.assertEqual(result["status"], "HOLD")
        self.assertIn("rigunion", result["held"])
        self.assertNotIn("combined_geomean", result)

    def test_rejected_adjustment_stops_before_timing_and_leaves_no_inputs(self):
        def reject(binary, *args):
            raise RuntimeError("unsupported dimensions")

        with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
            root = Path(tmp)
            projects = root / "projects"
            projects.mkdir()
            stack.enter_context(patch.multiple(census, REPORT=root, PROJ=projects, invoke=reject))
            stack.enter_context(patch.object(expression_scenes, "SCENES", {"rigsmall": None}))
            stack.enter_context(contextlib.redirect_stderr(io.StringIO()))
            timed = stack.enter_context(patch.object(ci_gate, "run"))
            self.assertEqual(ci_gate.run_corpus(), 2)
            timed.assert_not_called()
            self.assertFalse(list(projects.iterdir()))
            self.assertFalse((root / "gate.json").exists())
            failure = read(root / "preflight.json")
            self.assertEqual(failure["scene"], "rigsmall")
            self.assertIn("unsupported dimensions", failure["error"])

    def test_preflight_projects_are_discarded_before_paired_generation(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
            projects = Path(tmp)
            staged = []

            def generate(producer, scene):
                path = producer.PROJ / (scene + ".ecproj")
                path.write_text("fresh" if producer is census else "scratch")
                if producer is not census:
                    staged.append(path)
                return path

            def measure(holds, codec, *, comparison_label):
                self.assertEqual(comparison_label, "combined")
                self.assertEqual({p.stem for p in staged}, set(expression_scenes.SCENES))
                self.assertFalse(any(p.exists() for p in staged))
                self.assertFalse(list(projects.iterdir()))
                self.assertEqual(census.plan_for("rigsmall").read_text(), "fresh")
                return 1  # A valid preflight must still propagate a timing HOLD.

            stack.enter_context(patch.multiple(census, PROJ=projects, plan_for=census.plan_for,
                                               check_output=census.check_output))
            stack.enter_context(patch.object(expression_scenes, "generate", generate))
            stack.enter_context(patch.object(ci_gate, "run", measure))
            self.assertEqual(ci_gate.run_corpus(comparison_label="combined"), 1)

    def test_hold_profile_remains_sensitive_to_card_slowdown(self):
        def seed(scene, side, i, row):
            if scene == "cards4k" and os.environ["EFFECTCRAFT_TESSERA_CARD_HOLDS"] == "1":
                row["ns"] *= 2

        code, report = self.trial(seed, holds_profile=True)
        self.assertEqual(code, 1)
        self.assertEqual(list(report["held"]), ["cards4k"])
        self.assertEqual(report["including_held"]["ns"]["worst"], "cards4k")

    def test_seeded_slowdown_survives_improvements_elsewhere(self):
        def seed(scene, side, i, row):
            if side == "plain":
                row["ns"] = row["ns"] * (125 if scene == "moving4k" else 50) // 100

        code, report = self.trial(seed)
        self.assertEqual(code, 1)
        self.assertGreater(report["including_held"]["ns"]["geomean"], 1)
        self.assertEqual(list(report["held"]), ["moving4k"])
        self.assertIn("ns regression", report["held"]["moving4k"][0])

    def test_isolated_outlier_and_exact_boundary_pass(self):
        def noise(scene, side, i, row):
            if side == "plain":
                row["kib"] = 1200
                if i == 1:
                    row["ns"] *= 4

        code, report = self.trial(noise)
        self.assertEqual(code, 0, report)
        self.assertEqual(report["scenes"].keys(), FRAMES.keys())

    def test_added_slowdown_is_not_diluted_by_the_original_corpus(self):
        def seed(scene, side, i, row):
            if side == "plain" and scene == "zoom4k":
                row["ns"] *= 2

        code, report = self.trial(seed)
        self.assertEqual(code, 1)
        self.assertEqual(list(report["held"]), ["zoom4k"])
        self.assertEqual(report["including_held"]["ns"]["worst"], "zoom4k")
        self.assertLess(report["including_held"]["ns"]["geomean"],
                        report["original_including_held"]["ns"]["geomean"])
        self.assertIn("zoom4k", ci_gate.summary(report))

    def test_order_bias_and_changed_outputs_cannot_claim_tenfold(self):
        def seed(scene, side, i, row):
            if side != "plain":
                return
            if scene in ("titlemb", "movinglong") or (scene == "title4k" and i % 2):
                row["ns"] //= 12
            if scene == "movinglong":
                row["digest"] = digest("different bytes")

        code, report = self.trial(seed)
        self.assertEqual(code, 1)
        self.assertEqual(report["tenfold_scenes"], ["titlemb"])
        title = report["scenes"]["title4k"]["ns"]
        self.assertGreater(title["ratio"], 10)
        self.assertLess(title["by_first"]["plain"], 10)
        self.assertIn("movinglong", report["held"])
        self.assertEqual(report["scenes"]["movinglong"]["output"], "identical decode")

    def test_memory_majority_and_correctness_holds(self):
        def corrupt(scene, side, i, row):
            if side == "plain":
                if scene == "cards" and i >= 3:
                    row["kib"] *= 2
                if scene == "alpha":
                    row["digest"] = digest("different")
                if scene == "odd":
                    row["timing"]["reused_frames"] = 1
                if scene == "demo":
                    row["timing"]["gpu_fallback_frames"] = 1

        code, report = self.trial(corrupt)
        self.assertEqual(code, 1)
        self.assertEqual(set(report["held"]), {"cards", "alpha", "odd", "demo"})

    def test_job_time_must_fit_inside_the_measured_process(self):
        def impossible(scene, side, i, row):
            if (scene, side, i) == ("cards4k", "plain", 2):
                row["timing"]["wall_seconds"] = 2 * row["ns"] / 1e9

        code, report = self.trial(impossible)
        self.assertEqual(code, 2)
        self.assertIn("cards4k", report["errors"])
        self.assertNotIn("tenfold_scenes", report)

    def test_partial_run_bad_frame_count_and_wrong_renderer_never_score(self):
        def broken(scene, side, i, row):
            if scene == "title" and i == 5:
                raise RuntimeError("interrupted export")
            if scene == "moving":
                row["timing"]["frames"] -= 1
            if scene == "deep":
                row["timing"]["renderer"] = "GPU Acceleration"

        code, report = self.trial(broken)
        self.assertEqual(code, 2)
        self.assertEqual(set(report["errors"]), {"title", "moving", "deep"})
        self.assertNotIn("including_held", report)
        self.assertNotIn("original_including_held", report)
        self.assertNotIn("previous_including_held", report)
        self.assertNotIn("before_mattes_including_held", report)
        self.assertNotIn("before_adjustments_including_held", report)
        self.assertNotIn("adjustment_cost", report)
        self.assertNotIn("matte_cost", report)
        self.assertNotIn("tenfold_scenes", report)
        self.assertNotIn("Geomean", ci_gate.summary(report))

    def test_incorrect_plan_and_unverified_output_have_no_score(self):
        def wrong_plan(scene):
            plan = expected_plan(scene)
            if scene == "odd":
                plan["requested"] = [1920, 1080]
            return plan

        def check(plan, path):
            if plan["scene"] == "deep":
                raise ValueError("bad 10-bit decode")
            return dict(decoded=digest("decoded"), pcm_sha256=digest("audio"),
                        alpha_range=[0, 120], first_frame_luma_levels=512,
                        sample_frames=list(expression_scenes.SAMPLES), sample_widths=[60, 90, 120, 60])

        code, report = self.trial(lambda *_: None, plan_for=wrong_plan, receipt_for=check)
        self.assertEqual(code, 2)
        self.assertEqual(set(report["errors"]), {"odd", "deep"})
        self.assertIn("bad 10-bit decode", report["errors"]["deep"])

    def test_identical_frozen_expression_outputs_cannot_score(self):
        def frozen(plan, path):
            return dict(decoded=digest("same fallback"), pcm_sha256=digest("audio"),
                        alpha_range=[0, 120], first_frame_luma_levels=512,
                        sample_frames=list(expression_scenes.SAMPLES), sample_widths=[90] * 4)

        code, report = self.trial(lambda *_: None, receipt_for=frozen)
        self.assertEqual(code, 2)
        self.assertEqual(set(report["errors"]), set(expression_scenes.SCENES))
        self.assertNotIn("including_held", report)
        self.assertNotIn("slider_over_keyed", report)

    def test_rig_cost_needs_matching_decodes_between_projects(self):
        def costly(scene, side, i, row):
            if scene == "rig" and side == "base":
                row["ns"] *= 12

        code, report = self.trial(costly)
        self.assertEqual(code, 0)
        cost = report["slider_over_keyed"]
        self.assertGreater(cost["base"], 10)
        self.assertLess(cost["head"], cost["base"])

        def changed(plan, path):
            return dict(decoded=digest(plan["scene"]), pcm_sha256=digest("audio"),
                        alpha_range=[0, 120], first_frame_luma_levels=512,
                        sample_frames=list(expression_scenes.SAMPLES), sample_widths=[60, 90, 120, 60])

        _, report = self.trial(costly, receipt_for=changed)
        self.assertIn("withheld", report["slider_over_keyed"])
        self.assertNotIn("base", report["slider_over_keyed"])

    def test_markers_must_move_when_the_plate_expands(self):
        def layout(half_width, blank=False):
            line = bytearray(3840)
            for start, end in ((1420, 1460), (1920 - half_width, 1920 + half_width), (2380, 2420)):
                line[start:end] = bytes([220]) * (end - start)
            plane = line * 1271
            if not blank:
                for y in range(1020, 1120):
                    for x in (1640, 2180):
                        start = y * 3840 + x
                        plane[start:start + 20] = bytes(20)
            return expression_scenes.layout("bounds4k", 15, plane, 3840)

        self.assertGreater(layout(400), 0)
        with self.assertRaisesRegex(ValueError, "stale shape bounds"):
            layout(440)
        with self.assertRaisesRegex(ValueError, "headline missing"):
            layout(400, blank=True)

    def test_matte_cost_requires_matching_outputs_and_visible_blur(self):
        def seed(scene, side, i, row):
            if scene == "rigmattemb":
                row["ns"] *= 6 if side == "base" else 2

        code, report = self.trial(seed, receipt_for=clean_receipt)
        self.assertEqual(code, 0)
        self.assertTrue(report["matte_cost"]["base"]["over_fivefold"])
        self.assertFalse(report["matte_cost"]["head"]["over_fivefold"])
        self.assertGreater(report["including_held"]["ns"]["geomean"],
                           report["before_mattes_including_held"]["ns"]["geomean"])

        def wrong(plan, path):
            result = clean_receipt(plan, path)
            if plan["scene"] == "rigmattemb":
                result["decoded"] = digest("wrong matte")
            return result

        _, mismatch = self.trial(seed, receipt_for=wrong)
        self.assertIn("withheld", mismatch["matte_cost"])
        _, frozen = self.trial(seed, receipt_for=lambda p, f: clean_receipt(dict(scene="rigsharp"), f))
        self.assertIn("withheld", frozen["matte_cost"])

    def test_matte_rig_tile_and_fill_channels_are_zero_or_full(self):
        for scene in expression_scenes.MATTED:
            shapes = [params for cmd, params in expression_scenes.rig(scene)
                      if cmd == "layer.newShape"]
            for prefix in ("Tile ", "Fill "):
                with self.subTest(scene=scene, prefix=prefix):
                    colors = [shape["fill"] for shape in shapes if shape["name"].startswith(prefix)]
                    self.assertTrue(colors)
                    for color in colors:
                        self.assertRegex(color, r"^#(?:00|[fF]{2}){3}$")

    def test_reused_matte_on_the_wrong_tile_is_rejected(self):
        layers = []
        for i in range(50):
            tile = dict(name=f"Tile {i}", id=i, switches=dict(video=False, motion_blur=True))
            fill = dict(name=f"Fill Tile {i}", switches=dict(video=True), track_matte=dict(layer=i, kind="Alpha"))
            layers.extend([tile, fill])
        item = dict(layers=layers, enable_motion_blur=True, shutter_angle=180)
        expression_scenes.verify_rig("rigmattemb", item)
        layers[-1]["track_matte"]["layer"] = 0
        with self.assertRaisesRegex(ValueError, "wrong tile matte"):
            expression_scenes.verify_rig("rigmattemb", item)

    def test_rig_rejects_one_tile_with_default_scale(self):
        plane = bytearray(1920 * 1080)
        for row in range(5):
            start = (108 + 216 * row) * 1920 + (128 if row % 2 == 0 else 64)
            for centre in range(start, start + 1920, 192):
                plane[centre - 60:centre + 60] = b"\xff" * 120
        self.assertGreater(expression_scenes.layout("rig", 15, plane, 1920), 0)
        with self.assertRaisesRegex(ValueError, "wrong rig position"):
            expression_scenes.layout("rigkeys", 9, plane, 1920)
        plane[centre - 60:centre - 50] = plane[centre + 50:centre + 60] = bytes(10)
        with self.assertRaisesRegex(ValueError, "wrong rig scale"):
            expression_scenes.layout("rig", 15, plane, 1920)

    def test_batching_requires_stable_equivalent_adjustments_and_a_visible_change(self):
        def costly(scene, side, i, row):
            if scene == "rigmasked":
                row["ns"] *= 12 if side == "base" else 3

        code, report = self.trial(costly, receipt_for=clean_receipt)
        self.assertEqual(code, 0)
        self.assertTrue(report["adjustment_cost"]["base"]["tenfold_batching"])
        self.assertFalse(report["adjustment_cost"]["head"]["tenfold_batching"])
        self.assertNotIn("rigmasked", report["tenfold_scenes"])
        self.assertGreater(report["including_held"]["ns"]["geomean"],
                           report["before_adjustments_including_held"]["ns"]["geomean"])

        def different(plan, path):
            result = clean_receipt(plan, path)
            if plan["scene"] == "rigunion":
                result["decoded"] = digest("lost a rectangle")
            return result

        def held_control(scene, side, i, row):
            costly(scene, side, i, row)
            if scene == "rigsharp" and side == "plain":
                row["kib"] *= 2

        _, mismatch = self.trial(costly, receipt_for=different)
        _, invisible = self.trial(costly, receipt_for=lambda p, f: clean_receipt(dict(scene="rigsharp"), f))
        code, held = self.trial(held_control, receipt_for=clean_receipt)
        self.assertEqual(code, 1)
        for invalid in (mismatch, invisible, held):
            self.assertIn("withheld", invalid["adjustment_cost"])
            self.assertNotIn("base", invalid["adjustment_cost"])

    def test_adjustment_layout_rejects_missing_regions_spill_and_untouched_tiles(self):
        rows = expression_scenes.PATCH_ROWS
        packed = bytearray()
        for row in range(5):
            left = 192 + row * 384
            mask = bytearray(1920)
            mask[left:left + 192] = bytes([255]) * 192
            tiles = bytearray(mask)
            for col in range(10):
                x = 96 + col * 192
                tiles[x-45:x+45] = bytes([0 if left < x < left + 192 else 255]) * 90
            packed.extend(bytes(1920) + mask + tiles + mask + bytes(1920))

        def inspect(scene, data):
            return expression_scenes.layout(scene, 9, data, 1920, rows)

        for scene in expression_scenes.ADJUSTMENTS:
            self.assertGreater(inspect(scene, packed), 0)
            for y, x, length, value in ((604, 960, 192, 0), (620, 960, 192, 255), (540, 1011, 90, 255)):
                broken = packed.copy()
                start = rows.index(y) * 1920 + x
                broken[start:start + length] = bytes([value]) * length
                with self.assertRaises(ValueError):
                    inspect(scene, broken)

    def test_packed_layout_matches_full_planes_and_refuses_wrong_rows(self):
        packed, expected = bytearray(), []
        for frame, shift, radius in ((3, -32, 30), (9, 0, 45), (15, 32, 60), (27, -32, 30)):
            plane = bytearray([190]) * (1920 * 1080)
            for row in range(5):
                start = (108 + 216 * row) * 1920
                line = bytearray(1920)
                for col in range(10):
                    x = 96 + col * 192 + (-shift if row % 2 else shift)
                    line[x-radius:x+radius] = bytes([220]) * (2 * radius)
                plane[start:start + 1920] = line
                packed.extend(line)
            expected.append(expression_scenes.layout("rig", frame, plane, 1920))
        self.assertEqual(expression_scenes.sampled_widths("rig", 1920, packed), expected)
        for invalid in (packed[:-1], packed + b"\0", packed[1920:] + packed[:1920]):
            with self.assertRaises(ValueError):
                expression_scenes.sampled_widths("rig", 1920, invalid)


class ReplayTest(unittest.TestCase):
    def test_dropped_pulse_and_shifted_pulse_fail_even_with_matching_endpoints(self):
        groups = [[(offset, 0) for offset in range(replay.INTERVAL)] for _ in range(replay.GROUPS)]
        middle = replay.INTERVAL // 2
        for index, group in enumerate(groups):
            group[middle] = (middle, index % 2)

        def verify():
            replay.verify_motion("pulse", [picture for group in groups for picture in group])

        with self.assertRaises(ValueError):
            verify()
        pulse = replay.GROUPS // 2
        groups[pulse][middle] = (middle, 2)
        verify()
        groups[pulse], groups[pulse + 2] = groups[pulse + 2], groups[pulse]
        with self.assertRaises(ValueError):
            verify()

    def test_fast_replay_needs_muxed_frames_and_a_clean_control(self):
        def row(side, i, replayed):
            label = "built-in software encoder (not a hardware encoder)"
            if side == "plain":
                label += f", in-movie replay planned {replayed} frames, muxed {replayed}"
            timing = dict(frames=replay.FRAMES, encoder=label, renderer="Software Rendering")
            if side == "plain":
                timing["packet_replay"] = dict(planned_frames=replayed, muxed_frames=replayed)
            return dict(timing=timing, switches=replay.switches(side), cache=0,
                        ns=(1000 + i) * (12 if side == "base" else 1), kib=1000,
                        bytes=500, digest=digest("output"))

        count = replay.FRAMES - 2 * replay.INTERVAL
        rows = [{s: row(s, i, count) for s in (census.SIDES if i % 2 == 0 else census.SIDES[::-1])}
                for i in range(census.REPS)]
        data = dict(rows=rows, issues=[], checks={digest("output"): dict(decoded=digest("decoded"))})
        score, issues = replay.evaluate("alternate", data)
        self.assertFalse(issues)
        self.assertGreater(score["ns"]["ratio"], 10)
        self.assertTrue(replay.evaluate("unique", data)[1])
        timing = rows[-1]["plain"]["timing"]
        receipt = timing["packet_replay"]
        for invalid in (None, receipt | dict(muxed_frames=0), receipt | dict(first_miss="Capture")):
            with self.subTest(receipt=invalid), patch.dict(timing, packet_replay=invalid):
                self.assertTrue(replay.evaluate("alternate", data)[1])
        with patch.dict(rows[0]["base"]["timing"], packet_replay=receipt):
            self.assertTrue(replay.evaluate("alternate", data)[1])
        timing["encoder"] = timing["encoder"].replace(f"muxed {count}", "muxed 0")
        self.assertTrue(replay.evaluate("alternate", data)[1])


if __name__ == "__main__":
    unittest.main(verbosity=2)
