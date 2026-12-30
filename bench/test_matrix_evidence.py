"""Synthetic chart of four binaries with separately observed contrasts."""
from pathlib import Path
from types import SimpleNamespace
import unittest

from matrix_evidence import RELEASE, STACK, reconcile


class Evidence(unittest.TestCase):
    def setUp(self):
        self.head = "f"*40
        self.pairs = {"base-codec": ("base", "base-stack"), "head-codec": ("head", "head-stack"),
                      "application": ("base-stack", "head-stack"), "combined": ("base", "head-stack")}
        self.gate = SimpleNamespace(FRAMES={"demo": 1}, REGIMES={"demo": "demo"},
                                    picture_costs=lambda *_: ({}, {}),
                                    verify_codec=lambda *_: None, evaluate=lambda *_: ({}, []))
        common = dict(run="1.1", gate="g", generator="p", census="c")
        arms = {}
        for i, (key, rev) in enumerate((("base", RELEASE), ("head", self.head))):
            arms[key] = dict(revision=rev, sha256=str(i)*64)
            receipt = dict(attempt="1.1", patches=[dict(name=p.name, sha256=d) for p, d in STACK])
            arms[key+"-stack"] = dict(revision=rev, sha256=str(i+2)*64, receipt=receipt)
        self.files = {}
        for key, (a, b) in {"stock": ("base", "head"), **self.pairs}.items():
            root = Path(".") if key == "stock" else Path(key)
            self.files[root/"manifest.json"] = dict(**common, base=arms[a], head=arms[b], arms=arms)
            label = "base/head" if key == "stock" else f"{a} vs {b}"
            attempt = f"{len(self.files):032x}"
            self.files[root/"gate.json"] = dict(attempt=attempt, comparison=label, mode="fresh-process CPU, disk cache off",
                                                 errors={}, held={}, scenes={"demo": {}}, status="PASS")
            rows = [{side: dict(ns=400 if side == "base" else 100) for side in order}
                    for order in [("base", "plain"), ("plain", "base")] * 2 + [("base", "plain")]]
            for i, pair in enumerate(rows):
                for slot, side in enumerate(pair, 2 * i):
                    pair[side]["launch"] = [attempt, "demo", slot, side]
            self.files[root/"demo.json"] = dict(plan={}, sources={"demo.ecproj": "a"}, checks={"digest": {"decoded": "movie"}}, rows=rows)

    def result(self, base=RELEASE):
        return reconcile(Path("."), self.gate, self.pairs, self.files.__getitem__, base, self.head)

    def test_cpu_guard(self):
        def guarded():
            return reconcile(Path("."), self.gate, self.pairs, self.files.__getitem__,
                             RELEASE, self.head, cpu_guard=True)

        with self.assertRaisesRegex(ValueError, "child_cpu_ns"):
            guarded()
        with self.assertRaisesRegex(ValueError, "v0.27.1"):
            reconcile(Path("."), self.gate, self.pairs, self.files.__getitem__,
                      self.head, self.head, cpu_guard=True)
        for data in self.files.values():
            for pair in data.get("rows", []):
                pair["base"]["child_cpu_ns"] = 100
                pair["plain"]["child_cpu_ns"] = 105
        rows = self.files[Path("combined/demo.json")]["rows"]
        for i in range(3):
            self.assertEqual(guarded()["status"], "PASS")
            rows[i]["plain"]["child_cpu_ns"] += 1
        result = guarded()
        self.assertIn("combined_cpu", result["held"]["demo"])
        self.assertEqual(result["paired_base_candidate_cpu_ns"]["demo"]["combined"][0], [100, 106])
        self.assertEqual(self.result()["status"], "PASS")
        rows[0]["plain"]["child_cpu_ns"] = 100
        for invalid in (True, 0, -1, 1.5, "1", None):
            self.files[Path("demo.json")]["rows"][4]["base"]["child_cpu_ns"] = invalid
            with self.assertRaisesRegex(ValueError, "stock/demo.*child_cpu_ns"):
                guarded()

    def test_individual_fourfold_wins_do_not_establish_a_tenfold_combined_gain(self):
        result = self.result()
        self.assertFalse(result["tenfold_every_scene_and_pair"])
        self.assertAlmostEqual(result["combined_geomean"], 4)
        rows = self.files[Path("combined/demo.json")]["rows"]
        for row in rows:
            row["base"]["ns"] = 1200
        self.assertTrue(self.result()["tenfold_every_scene_and_pair"])
        rows[-1]["base"]["ns"] = 900
        self.assertFalse(self.result()["tenfold_every_scene_and_pair"])

    def test_scene_file_cannot_replace_the_recorded_score(self):
        def score(_, data):
            row = data["rows"][0]
            return {"ns": {"ratio": row["base"]["ns"] / row["plain"]["ns"]}}, []

        self.gate.evaluate = score
        for name in ["stock", *self.pairs]:
            root = Path(".") if name == "stock" else Path(name)
            self.files[root/"gate.json"]["scenes"]["demo"] = score("demo", self.files[root/"demo.json"])[0]
        self.assertFalse(self.result()["tenfold_every_scene_and_pair"])
        # Same plan and decoded frames, but the file no longer matches the gate.
        for row in self.files[Path("combined/demo.json")]["rows"]:
            row["base"]["ns"] = 1000
        with self.assertRaisesRegex(ValueError, "combined/demo"):
            self.result()

    def test_tenfold_requires_every_nanosecond(self):
        rows = self.files[Path("combined/demo.json")]["rows"]
        for row in rows:
            row["plain"]["ns"] = 2**51
            row["base"]["ns"] = 10 * row["plain"]["ns"]
        self.assertTrue(self.result()["tenfold_every_scene_and_pair"])
        rows[-1]["base"]["ns"] -= 1
        self.assertFalse(self.result()["tenfold_every_scene_and_pair"])

    def test_wrong_release_and_mixed_attempt_cannot_supply_evidence(self):
        with self.assertRaises(ValueError):
            self.result("a"*40)
        self.files[Path("application/manifest.json")]["run"] = "1.2"
        with self.assertRaises(ValueError):
            self.result()

    def test_cross_contrast_input_change_or_prior_hold_withholds_aggregate(self):
        sources = self.files[Path("combined/demo.json")]["sources"]
        sources["demo.ecproj"] = "b"
        self.assertNotIn("combined_geomean", self.result())
        sources["demo.ecproj"] = "a"
        self.files[Path("head-codec/gate.json")].update(held={"demo": ["changed decode"]}, status="HOLD")
        self.assertNotIn("combined_geomean", self.result())

    def test_missing_duplicate_reordered_and_restarted_launches(self):
        rows = self.files[Path("combined/demo.json")]["rows"]
        for changed in (rows[:-1], [rows[2], *rows[1:]], [rows[2], rows[1], rows[0], *rows[3:]]):
            self.files[Path("combined/demo.json")]["rows"] = changed
            with self.assertRaises(ValueError):
                self.result()
        self.files[Path("combined/demo.json")]["rows"] = rows
        rows[-1]["plain"]["launch"][0] = "a" * 32
        with self.assertRaisesRegex(ValueError, "restarted"):
            self.result()
