"""Synthetic ordered samples for the supplementary HEVC decision."""
import unittest

from hevc_matrix import SCENES, decision


def trial(scene, base=200, head=100):
    def row(ns):
        return dict(ns=ns, kib=100, cache=0, timing={}, digest="movie")
    rows = [{side: row(base if side == "base" else head) for side in order}
            for order in [("base", "plain"), ("plain", "base")] * 5]
    for i, pair in enumerate(rows):
        for slot, side in enumerate(pair, 2 * i):
            pair[side]["launch"] = ["run", scene, slot, side]
    return dict(rows=rows, issues=[])


class CodecDecision(unittest.TestCase):
    def test_no_shortcut_for_a_partial_or_misordered_block(self):
        samples = {s: trial(s) for s in SCENES}
        with self.assertRaises(ValueError):
            decision(dict(list(samples.items())[1:]), "run")
        rows = samples["deep"]["rows"]
        rows[1] = rows[0]
        with self.assertRaises(ValueError):
            decision(samples, "run")

    def test_single_changed_movie_withholds_all_timing_credit(self):
        samples = {s: trial(s) for s in SCENES}
        samples["cards"]["rows"][-1]["plain"]["digest"] = "different"
        result = decision(samples, "run")
        self.assertEqual(result["status"], "HOLD")
        self.assertNotIn("geomean", result)

    def test_mean_cannot_hide_a_slow_scene(self):
        samples = {s: trial(s) for s in SCENES}
        samples["footage"] = trial("footage", 100, 106)
        self.assertEqual(decision(samples, "run")["status"], "HOLD")
        samples["footage"] = trial("footage", 100, 105)
        self.assertEqual(decision(samples, "run")["status"], "PASS")
        self.assertEqual(decision({s: trial(s, 149, 100) for s in SCENES}, "run")["status"], "KILL")


if __name__ == "__main__":
    unittest.main()
