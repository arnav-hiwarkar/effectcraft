import unittest

from eligibility import replay, report, synthetic

def job(kind, *keys, contract="video", wait=10):
    return dict(kind=kind, contract=contract, wait=wait, pieces=[[key, 1] for key in keys])

def history(*jobs, name="sample"):
    return dict(id=name, scene="sample", exports=list(jobs))

class Eligibility(unittest.TestCase):
    def test_only_prior_compatible_known_units(self):
        rows = replay(history(job("cold", "a", "a", None),
                              job("edited", "a", contract="changed"),
                              job("edited", "a", "a", None, "new")))
        self.assertEqual([r[3] for r in rows], [0, 0, 2])
        self.assertEqual(rows[-1][4], 1)  # one eviction loses both occurrences

    def test_invalid_evidence(self):
        cold = job("cold", "a")
        for traces in ([history(cold)] * 2, [history(job("edited"))],
                       [history(job("cold", "a", "b", wait=1))],
                       [history(job("cold", wait=True))], [history(cold, cold)]):
            with self.subTest(traces=traces), self.assertRaises(ValueError):
                report(traces)

    def test_independent_kills_and_strict_boundaries(self):
        def population(hits, wait):
            for i in range(500):
                yield history(job("cold", "a", wait=1),
                              job("repeat", "a", wait=1),
                              job("edited", "a" if i < hits else "b", wait=wait),
                              name=str(i))
        self.assertEqual(report(population(74, 1))["model_gate"], "kill")
        self.assertEqual(report(population(75, 1))["model_gate"], "survives")
        self.assertEqual(report(population(500, 18))["model_gate"], "survives")
        self.assertEqual(report(population(500, 19))["model_gate"], "kill")

    def test_ripple_and_negative_controls(self):
        result = report(synthetic())
        self.assertEqual(result["traces"], 500)
        for kind in ("cold", "global"):
            self.assertFalse(result["groups"]["kind/" + kind]["saved"])
        histories = result["histories"]
        self.assertGreater(histories["cuts-only/HEVC-CQ/ripple"]["saved"], 0)
        prefix = histories["cuts-only/AVC-placed/ripple"]["saved"]
        self.assertGreater(prefix, 0)
        self.assertLess(prefix, histories["cuts-only/HEVC-CQ/ripple"]["saved"])
        self.assertFalse(histories["cuts-only/HW/small"]["saved"])
        self.assertGreater(histories["cuts-only/HW/repeat"]["saved"], 0)

    def test_partial_population_and_correlated_hits(self):
        result = report([history(job("cold", "a", "b"), job("edited", "a", "a", "b"))])
        self.assertEqual(result["model_gate"], "insufficient")
        half = result["totals"]["sensitivity"]["0.5"]
        self.assertEqual(half["edited_pct"], 75)
        self.assertEqual(half["wait_pct"], 7.5)

    def test_shifted_mix_can_reverse_verdict(self):
        cold = report(synthetic("cold-dominant"))
        self.assertEqual(cold["model_gate"], "kill")
        self.assertGreater(cold["totals"]["benefited"], cold["totals"]["edited"] / 2)
        global_edits = report(synthetic("global-heavy"))
        self.assertEqual(global_edits["model_gate"], "kill")
        self.assertGreater(global_edits["totals"]["saved"] * 10, global_edits["totals"]["wait"])
