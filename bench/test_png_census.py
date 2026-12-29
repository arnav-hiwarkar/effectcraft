"""Synthetic traces model execution paths, never export benchmarks."""

import subprocess
import tempfile
import unittest
from pathlib import Path

from png_census import analyze, cover, decode, events


def batch(first, end, reps, ns, *, carry=0, disk=0, shared=False):
    held = end - first - len(reps) - disk - carry
    parts = "enabled" if shared else "renderer_or_layout"
    return (f"png_census batch first={first} end={end} ns={ns} skipped=0 disk={disk} recent=0 "
            f"carry={carry} held={held} proof=eligible unknown=0 parts={parts} slot=none "
            f"rgba=0 matte=0 renderer=Some(Cpu) reps={reps}")


def score(frames, *lines):
    done = f"png_census done total={len(frames)} ns=100 width=4 height=4 gpu_attached=true disk_configured=true disk_active=true"
    return analyze(list(events([*lines, done])), frames)


class Census(unittest.TestCase):
    def test_repeat_proof_uses_frame_indices_after_file_hits_and_carry(self):
        # Only 3 and 5 repeat, across a batch boundary and a disk hit.
        first = batch(0, 3, [0, 1, 2], 20)
        mixed = batch(3, 7, [3, 5, 6], 50, disk=1).replace("unknown=0", "unknown=2")
        row = mixed + " unkeyed=[3, 6]"
        report = score("abccdde", first, row)
        counts = report["counts"]
        self.assertEqual(counts["repeat_unkeyed_representatives"], 1)
        self.assertEqual(counts["repeat_keyed_representatives"], 1)
        self.assertEqual(report["modes"]["repeat_no_key=unproven_picture"], 1)
        swapped = score("abccdde", first, mixed + " unkeyed=[3, 5]")
        self.assertEqual(swapped["counts"]["repeat_unkeyed_representatives"], counts["repeat_representatives"])
        carried = batch(3, 5, [4], 30, carry=1) + " unkeyed=[]"
        self.assertFalse(score("abccd", first, carried)["counts"]["repeat_keyed_representatives"])

    def test_legacy_mixed_proof_stays_unknown_and_bypasses_keep_their_reason(self):
        mixed = batch(0, 3, [0, 1, 2], 40).replace("unknown=0", "unknown=1")
        probing = batch(3, 4, [3], 20).replace("eligible unknown=0", "probing unknown=1")
        report = score("aabb", mixed, probing)
        counts = report["counts"]
        self.assertEqual(counts["repeat_unclassified_representatives"], 1)
        self.assertEqual(counts["repeat_unkeyed_representatives"], 1)
        self.assertEqual(report["modes"]["repeat_no_key=probing"], 1)
        self.assertFalse(counts["repeat_keyed_representatives"])

    def test_unkeyed_indices_must_match_representatives_and_count(self):
        row = batch(0, 3, [0, 2], 40, disk=1).replace("unknown=0", "unknown=2")
        for indices in ("[0]", "[0, 0]", "[0, 1]", "[2, 0]", "[false, 2]", "[0, 2.0]", "null"):
            with self.subTest(indices=indices), self.assertRaisesRegex(ValueError, "unkeyed"):
                score("aaa", row + " unkeyed=" + indices)

    def test_static_child_shadow_checks_even_unkeyed_frames_across_batches(self):
        lines = [batch(i, i + 1, [i], 20).replace("unknown=0", "unknown=1") for i in range(3)]
        done = "png_census done total=3 ns=100 width=4 height=4 static_child="
        trace = list(events([*lines, done + "constant unique_visits=29 expanded_visits=38228"]))
        self.assertEqual(analyze(trace, "aaa")["counts"]["representatives"], 3)
        with self.assertRaisesRegex(ValueError, "static child"):
            analyze(trace, "aba")
        analyze(list(events([*lines, done + "sampling"])), "aba")

    def test_deep_hidden_color_low_bit_survives_frame_hashing(self):
        # Original one-pixel samples, differing only below 8-bit precision.
        with tempfile.TemporaryDirectory() as directory:
            pattern = str(Path(directory) / "deep-%d.png")
            subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "rawvideo",
                            "-pixel_format", "rgba64be", "-video_size", "1x1", "-i", "-",
                            "-threads", "1", pattern], input=bytes(8) + bytes([0, 1]) + bytes(6), check=True)
            info = dict(first_number=1, total=2, width=1, height=1, bits=16, channels="Rgba")
            first, second = decode(pattern, info)
            self.assertNotEqual(first, second)

    def test_corpus_separates_depth_and_channels(self):
        from png_corpus import summarize

        row = dict(score("ab", batch(0, 2, [0, 1], 50)), scene="motion", regime="cold", layers=None)
        rows = [dict(row, export=dict(row["export"], bits=bits, channels=channels))
                for bits, channels in [(8, "Rgb"), (16, "Rgb"), (16, "Alpha")]]
        self.assertTrue(all(len(group["trials"]) == 1 for group in summarize(rows)))


    def test_overlapping_workers_do_not_inflate_encode_or_wall(self):
        # End events arrive out of order. Two encoders overlap each other
        # and one draw. Charging their durations separately would pass 15%.
        lines = ["png_census span stage=encode start=12 end=24",
                 "png_census span stage=render start=0 end=18",
                 "png_census span stage=encode start=10 end=22",
                 "png_census span stage=write start=24 end=40",
                 batch(0, 2, [0, 1], 80),
                 "png_census done clock_ns=90 total=2 ns=100 width=4 height=4"]
        report = analyze(list(events(lines)), "ab")
        split = report["stages"]["wall_ns"]
        self.assertEqual(sum(split.values()), 100)
        self.assertEqual(split["overlap"], 8)
        self.assertEqual(split["encode"], 6)
        self.assertEqual(report["png_encode"]["upper_ns"], 14)
        self.assertEqual(report["png_encode"]["screen"], "below_15_percent")
        with self.assertRaisesRegex(ValueError, "encode span"):
            analyze(list(events(lines[1:])), "ab")
        with self.assertRaisesRegex(ValueError, "interval"):
            analyze(list(events([lines[0].replace("end=24", "end=95"), *lines[1:]])), "ab")

    def test_free_stage_screen_counts_overlap_and_keeps_exact_boundary(self):
        from png_census import stage_times

        spans = [dict(stage="render", start=0, end=20),
                 dict(stage="convert", start=2, end=5),
                 dict(stage="write", start=8, end=10)]
        stages = stage_times(spans, dict(clock_ns=20, ns=23), 0)
        self.assertFalse(stages["wall_ns"]["convert"])
        self.assertNotIn("convert", stages["below_1_15x_ceiling"])
        self.assertIn("write", stages["below_1_15x_ceiling"])

    def test_legacy_and_all_cached_are_distinct(self):
        cached = batch(0, 2, [], 20, disk=2)
        self.assertIsNone(score("ab", cached)["stages"])
        done = "png_census done clock_ns=90 total=2 ns=100 width=4 height=4"
        report = analyze(list(events([cached, done])), "ab")
        self.assertEqual(report["stages"]["union_ns"]["encode"], 0)


    def test_dense_and_held_have_no_residual_even_at_opposite_repeat_rates(self):
        for frames, reps in [("abcd", [0, 1, 2, 3]), ("aaaa", [0])]:
            report = score(frames, batch(0, 4, reps, 90))
            self.assertEqual(report["verdict"], "kill_principal")
            self.assertFalse(report["candidate_batch_ns"])

    def test_mixed_batch_charged_once_including_cross_boundary_repeat(self):
        for ns, verdict in [(24, "kill_principal"), (25, "insufficient_alone"),
                            (40, "insufficient_alone"), (41, "needs_ablation")]:
            report = score("aaab", batch(0, 1, [0], 20), batch(1, 4, [1, 2, 3], ns))
            self.assertEqual(report["verdict"], verdict)
            self.assertEqual(report["candidate_batch_ns"], ns)

    def test_carried_file_can_still_request_partial_pixels(self):
        draw = "png_census draw mode=checked frames=2 pixels=[(1, 3), (2, 16)]"
        report = score("aab", batch(0, 1, [0], 10), draw,
                       batch(1, 3, [2], 60, carry=1, shared=True))
        counts = report["counts"]
        self.assertGreater(counts["repeat_requested_px"], 0)
        self.assertLess(counts["repeat_requested_px"], counts["requested_px"])
        self.assertFalse(counts["repeat_representatives"])
        self.assertEqual(report["verdict"], "needs_ablation")

    def test_disk_and_period_do_not_count_as_redraws(self):
        report = score("aabaab", batch(0, 3, [0, 2], 80, disk=1),
                       "png_census cycle first=3 end=6")
        self.assertEqual(report["verdict"], "kill_principal")
        self.assertGreater(report["counts"]["avoided_request_px"], report["counts"]["requested_px"])
        self.assertEqual(report["png_encode"]["upper_ns"], 80)

    def test_missing_damage_gaps_and_impossible_wall_withhold_verdict(self):
        for row in [batch(0, 2, [0], 90, shared=True), batch(1, 2, [1], 50),
                    batch(0, 2, [0, 1], 101), batch(0, 2, [1, 1], 50)]:
            with self.assertRaises(ValueError):
                score("aa", row)
        with self.assertRaises(ValueError):
            analyze(list(events([batch(0, 2, [0], 50)])), "aa")

    def test_layer_visits_distinguish_unobserved_from_declined(self):
        self.assertIsNone(cover(["unrelated logger"]))
        result = cover(["TRACE [worker] effectcraft_cover: " + msg for msg in [
            "cpu_cover job=Some(1) comp=1 tick=2 candidates=3 overwritten=1 solid=1",
            "GPU visible=2 hidden=0 solid=0",
            "cpu_nested_trim job=None before=16 after=4",
            "cpu_matte outcome=provider_limited frame=16 pixels=4",
            "cpu_blur outcome=no_matching_predecessor",
        ]])
        self.assertGreater(result["cpu_cover.hidden_layers"], result["cpu_cover.hidden"])
        self.assertTrue(result["GPU.no_cover"])
        self.assertGreater(result["nested_trim_px"], 0)
        self.assertGreater(result["matte_outside_body_px"], 0)
        self.assertNotIn("blur_reused_px", result)

    def test_proof_work_stays_with_its_outcome_before_lookup(self):
        prefix = "TRACE [worker] effectcraft_cover: "
        result = cover([prefix + msg for msg in [
            "cpu_dependency_walk visits=8 outcome=refused",
            "cpu_dependency_walk visits=3 outcome=complete",
            "cpu_dependency_walk visits=2 outcome=refused",
            "cpu_held_walk visits=17 outcome=refused",
            "cpu_content_key outcome=no_cache",
            "cpu_content_key outcome=nested",
            "cpu_content_key outcome=refused",
            "cpu_content_key outcome=direct",
        ]])
        self.assertEqual(result["cpu_dependency_walk.refused_visits"], 8 + 2)
        self.assertEqual(result["cpu_dependency_walk.refused"], 2)
        self.assertEqual(result["cpu_dependency_walk.complete_visits"], 3)
        self.assertEqual(result["cpu_held_walk.refused_visits"], 17)
        self.assertEqual(result["cpu_content_key.refused"], 1)
        self.assertEqual(result["cpu_content_key.nested"], 1)
        self.assertNotIn("cpu_content_key.miss", result)
        with self.assertRaises(ValueError):
            cover([prefix + "cpu_held_walk outcome=refused"])

    def test_footage_adds_to_cpu_cuts_but_is_already_in_gpu_totals(self):
        from png_corpus import summarize

        # Interleaved workers. A writer trace describes the same CPU cut,
        # and a failed opacity probe still draws the lower stack.
        layers = cover(["TRACE [worker] effectcraft_cover: " + msg for msg in [
            "Cpu writers=3 visible=5",
            "cpu_cover candidates=5 overwritten=2 solid=0",
            "cpu_cover candidates=6 overwritten=0 solid=1",
            "GPU visible=6 hidden=4 solid=1",
            "cpu_footage_decline outcome=not_opaque",
            "cpu_footage hidden=3",
            "GPU visible=2 hidden=0 solid=0",
        ]])
        self.assertEqual(layers["cpu_cover.candidate_layers"], 5 + 6)
        self.assertEqual(layers["cpu_cover.overwritten_layers"], 2)
        self.assertEqual(layers["cpu_cover.hidden_layers"], 2 + 1)
        self.assertEqual(layers["cpu_footage.hidden_layers"], 3)
        self.assertEqual(layers["cpu_footage.visits"], layers["cpu_footage_decline.not_opaque"])
        self.assertEqual(layers["GPU.candidate_layers"], 6 + 2)
        self.assertEqual(layers["GPU.hidden_layers"], 4)
        self.assertEqual(layers["GPU.footage_layers"], 4 - 1)
        row = dict(score("ab", batch(0, 2, [0, 1], 50)), scene="mixed", regime="cold", layers=layers)
        group, = summarize([row])
        self.assertIn("GPU.hidden", group["observed_scenes"])
        self.assertFalse(any(key.endswith("_layers") for key in group["observed_scenes"]))

    def test_impossible_cover_counts_are_not_evidence(self):
        for messages in [["GPU visible=4 hidden=1 solid=2"], ["cpu_cover candidates=2 overwritten=1 solid=2"],
                         ["cpu_cover candidates=4 overwritten=0 solid=2", "cpu_footage hidden=2"]]:
            with self.subTest(messages=messages), self.assertRaises(ValueError):
                cover(["TRACE effectcraft_cover: " + msg for msg in messages])

    def test_return_after_cut_only_moves_unlimited_history_ceiling(self):
        report = score("abab", batch(0, 2, [0, 1], 30), batch(2, 4, [2, 3], 50))
        self.assertEqual(report["verdict"], "kill_principal")
        self.assertGreater(report["unlimited_history_batch_share"], report["candidate_batch_share"])

    def test_repeated_trials_and_different_cache_regimes_do_not_promote_a_path(self):
        from png_corpus import summarize

        cold = dict(score("aa", batch(0, 2, [0], 50)), scene="title", regime="cold", layers=None)
        warm = dict(cold, scene="grid", regime="iterative")
        groups = list(summarize([cold, cold, warm]))
        self.assertTrue(all("held" in group["below_two_observed"] for group in groups))
        together, = summarize([cold, dict(warm, regime="cold")])
        self.assertNotIn("held", together["below_two_observed"])

    def test_encode_hit_is_still_a_render_request(self):
        row = batch(0, 2, [0, 1], 60).replace("slot=none", "slot=rgba").replace("rgba=0", "rgba=1")
        result = score("aa", row)
        self.assertEqual(result["counts"]["rgba_miss"], result["counts"]["rgba"])
        self.assertGreater(result["counts"]["repeat_draw_requests"], 0)

    def test_encode_ceiling_counts_mixed_wall_once_and_never_proves_exposure(self):
        for ns, screen in [(14, "below_15_percent"), (15, "unresolved"), (90, "unresolved")]:
            result = score("abcd", batch(0, 4, [0, 1, 2, 3], ns))
            self.assertFalse(result["candidate_batch_ns"])
            bound = result["png_encode"]
            self.assertEqual(bound["upper_ns"], ns)
            self.assertFalse(bound["lower_ns"])
            self.assertEqual(bound["screen"], screen)

    def test_repeat_redraw_hits_add_no_encode_wall(self):
        for slot in ("matte", "rgba"):
            seed = batch(0, 2, [0, 1], 10).replace("slot=none", f"slot={slot}")
            hit = batch(2, 3, [2], 70).replace("slot=none", f"slot={slot}").replace(f"{slot}=0", f"{slot}=1")
            result = score("abb", seed, hit)
            self.assertGreater(result["candidate_batch_ns"], result["png_encode"]["upper_ns"])
            self.assertEqual(result["png_encode"]["screen"], "below_15_percent")

    def test_mismatched_cache_hit_cannot_erase_an_encode_batch(self):
        with self.assertRaises(ValueError):
            score("ab", batch(0, 2, [0, 1], 80).replace("rgba=0", "rgba=2"))
