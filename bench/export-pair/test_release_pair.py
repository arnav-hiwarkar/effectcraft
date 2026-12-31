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
subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", f"testsrc=s=64x48:r={rate}", "-frames:v", "8",
                "-vf", vf, *codec, "-bitexact", "-threads", "1", opt("--out")], check=True)
print(json.dumps({"rendered": [{"timing": {"frames": 8, "reused_frames": 8 if warm else 0}}]}))
"""


class ReleasePair(unittest.TestCase):
    def pair(self, fault, base="release"):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "p.ecproj").write_text("{}")
            for name, mode in (("base", base), ("fork", fault)):
                (root / name).write_text(FAKE % (sys.executable, mode))
                (root / name).chmod(stat.S_IRWXU)
            run = subprocess.run([sys.executable, "-B", HARNESS, root / "p.ecproj", root / "out", "--base", root / "base",
                                  "--fork", root / "fork", "--pairs", "1"], capture_output=True, text=True,
                                 env={"PATH": os.environ["PATH"], "EFFECTCRAFT_LEAK": "1"})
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

    def test_one_build_cannot_race_itself(self):
        run, result = self.pair("", base="")
        self.assertIn("identical builds", run.stderr)
        self.assertIsNone(result)


if __name__ == "__main__":
    unittest.main()
