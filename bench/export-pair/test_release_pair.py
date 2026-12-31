"""Drive the real harness and FFmpeg with stand-in CLIs that make one mistake each."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest

import release_pair

HARNESS = Path(__file__).with_name("release_pair.py")
FAKE = """#!%s
import json, os, pathlib, subprocess, sys
fault = %r
args = sys.argv[1:]
opt = lambda name: args[args.index(name) + 1] if name in args else None
raw, cache = opt("--format") == "uncompressed", opt("--disk-cache")
warm = cache and pathlib.Path(cache).exists()
if cache: os.makedirs(cache, exist_ok=True)
hue = 40 if fault == "frame" and raw else 0
rate = 12 if fault == "timing" and raw else 24
if os.environ.get("EFFECTCRAFT_LEAK"): sys.exit("inherited switch")
# Alter one late picture only.
vf = f"hue=h={hue}:enable='eq(n,7)',format=" + ("rgb24" if raw else "yuv420p")
codec = ["-c:v", "rawvideo"] if raw else ["-c:v", "mpeg4", "-q:v", "2"]
subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", f"testsrc=s=64x48:r={rate}", "-frames:v", "7" if fault == "short" and not raw else "8",
                "-vf", vf, *codec, "-bitexact", "-threads", "1", opt("--out")], check=True)
print(json.dumps({"rendered": [{"timing": {"frames": 8, "reused_frames": 8 if warm else 0}}]}))
"""


class ReleasePair(unittest.TestCase):
    def pair(self, fault, base="release", replay=False, encoder="software"):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "p.ecproj").write_text("{}")
            for name, mode in (("base", base), ("fork", fault)):
                (root / name).write_text(FAKE % (sys.executable, mode))
                (root / name).chmod(stat.S_IRWXU)
            run = subprocess.run([sys.executable, "-B", HARNESS, root / "p.ecproj", root / "out", "--base", root / "base",
                                  "--fork", root / "fork", "--pairs", "1", "--fork-encoder", encoder], capture_output=True, text=True,
                                 env={"PATH": os.environ["PATH"], "EFFECTCRAFT_LEAK": "1"})
            if replay:
                self.assertEqual(run.returncode, 0, run.stderr)
                out = root / "out"
                (out / "result.json").unlink()
                check = subprocess.run([sys.executable, "-B", HARNESS, "--validate", out],
                                       capture_output=True, text=True)
                self.assertEqual(check.returncode, 0, check.stderr)
                self.assertIn("fork_speedup", json.loads(check.stdout))
                return json.loads((out / "manifest.json").read_text()), [
                    json.loads(line) for line in (out / "jobs.jsonl").read_text().splitlines()]
            saved = root / "out/result.json"
            return run, json.loads(saved.read_text()) if saved.exists() else None

    def test_identical_pictures_earn_cold_and_repeat_ratios(self):
        run, result = self.pair("")
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(result["verdict"], "MEASURED")
        self.assertLessEqual({"fork_speedup", "repeat_speedup"}, result.keys())

    def test_altered_picture_or_timestamp_withholds_every_ratio(self):
        with ThreadPoolExecutor(2) as pool:
            for run, result in pool.map(self.pair, ("frame", "timing")):
                self.assertEqual(run.returncode, 1)
                self.assertIn("WRONG_FRAMES", result["blockers"][0])
                self.assertFalse([key for key in result if key.endswith("speedup")])

    def test_worse_delivery_or_stale_repeat_withholds_every_ratio(self):
        def screen(arm=None, quality=0.99, **fault):
            rows = [dict(arm=name, sha256="b" if name == "base" else "f", size=1000, process_s=1, max_rss_kib=1,
                         timing=dict(frames=8, reused_frames=8 if name == "repeat" else 0))
                    for _ in range(2) for name in ("base", "fork", "repeat")]
            for row in rows:
                if row["arm"] == arm:
                    row.update(fault)
            return release_pair.verdict(rows, dict(base=["tb", "0"], fork=["tb", "0"]), dict(base=0.99, fork=quality), 8)

        self.assertEqual(screen()["verdict"], "MEASURED")
        for result in (screen("repeat", sha256="s"), screen("repeat", timing=dict(frames=8, reused_frames=7)),
                       screen("fork", timing=dict(frames=8, reused_frames=8)), screen("fork", timing=dict(frames=7)),
                       screen("fork", size=1100), screen(quality=0.95)):
            self.assertTrue(result["blockers"])
            self.assertNotIn("fork_speedup", result)

    def test_hardware_bytes_may_vary_but_its_worst_movie_is_judged(self):
        rows = [dict(arm=name, sha256=f"{name}{i if name == 'fork' else 0}", size=1000, process_s=1, max_rss_kib=1, timing=dict(frames=8))
                for i in range(2) for name in ("base", "fork")]
        judge = lambda: release_pair.verdict(rows, dict(base=["tb"], fork=["tb"]), dict(base=0.99, fork=0.99), 8, True)["blockers"]
        self.assertFalse(judge())
        rows[-1]["size"] = 1100
        self.assertEqual(judge(), ["fork movie is larger"])

    def test_short_delivery_fails_despite_matching_cli_counts(self):
        run, result = self.pair("short")
        self.assertEqual(run.returncode, 1)
        self.assertIn("WRONG_FRAMES", str(result["blockers"]))
        self.assertNotIn("fork_speedup", result)

    def test_replay_checks_evidence_before_scoring(self):
        manifest, jobs = self.pair("", replay=True)
        judge = lambda: release_pair.validate(manifest, jobs)
        self.assertIn("repeat_speedup", judge())
        for row, key, value in (
            (jobs[0]["timing"], "frames", 7),
            (jobs[-1]["timing"], "reused_frames", 8.0),
            (jobs[-2]["timing"], "gpu_fallback_frames", 9),
            (jobs[-2]["timing"], "render_seconds", -1),
            (jobs[-1], "process_s", False),
            (jobs[-1], "cpu_s", float("inf")),
            (jobs[-1], "max_rss_kib", 0),
            (jobs[-2], "ssim", float("nan")),
            (jobs[0], "sha256", "placeholder"),
            (jobs[-1], "arm", "fork"),
            (manifest, "pairs", 2),
            (manifest, "pins_verified", False),
        ):
            with self.subTest(key=key):
                original = row.copy()
                row[key] = value
                result = judge()
                self.assertEqual(result["verdict"], "HOLD")
                self.assertFalse(any(k.endswith("speedup") for k in result))
                row.clear()
                row.update(original)
        jobs[1]["pictures"][-1] = jobs[1]["pictures"][1]
        self.assertIn("WRONG_FRAMES", str(judge()["blockers"]))

    def test_hardware_replay_requires_each_fork_quality_sample(self):
        manifest, jobs = self.pair("", replay=True, encoder="hardware")
        manifest["pairs"] = 2
        jobs.extend([jobs[-1].copy(), jobs[-2].copy()])
        self.assertIn("fork_speedup", release_pair.validate(manifest, jobs))
        del jobs[-2]["ssim"]
        self.assertEqual(release_pair.validate(manifest, jobs)["verdict"], "HOLD")

    def test_one_build_cannot_race_itself(self):
        run, result = self.pair("", base="")
        self.assertIn("identical builds", run.stderr)
        self.assertIsNone(result)


if __name__ == "__main__":
    unittest.main()
