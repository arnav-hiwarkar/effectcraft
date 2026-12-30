import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from allocator_ab import digest, run_case, verdict


def trials(mi=60, arena=80):
    return [{a: dict(ns=t, frames=1, kib=111 if a == "mi" else 100, hits=2,
                    requested_png_headroom=a == "arena", window_checks=3, window_declines=1, files={"a": "same"})
             for a, t in zip(("stock", "mi", "arena"), (100, mi, arena))} for _ in range(5)]


class AllocatorTests(unittest.TestCase):
    def test_elapsed_savings_boundary(self):
        self.assertEqual(verdict(trials())["decision"], "promote arena")
        self.assertEqual(verdict(trials(arena=81))["decision"], "kill arena")
        self.assertIsNone(verdict(trials(mi=101))["recovery"])

    def test_one_peak_or_bypass_blocks_promotion(self):
        rows = trials()
        rows[-1]["arena"]["kib"] = 111
        self.assertEqual(verdict(rows)["decision"], "hold")
        rows[-1]["arena"]["kib"] = 110
        self.assertEqual(verdict(rows)["decision"], "promote arena")
        rows[0]["arena"]["hits"] = 0
        self.assertEqual(verdict(rows)["decision"], "no consistent arena reuse")
        self.assertEqual(verdict(rows[:2])["decision"], "screen")

    def test_hits_without_live_admission_cannot_promote(self):
        rows = trials()
        arena = rows[-1]["arena"]
        arena["window_declines"] = arena["window_checks"]
        self.assertEqual(verdict(rows)["decision"], "no confirmed live window admission")
        self.assertFalse(verdict(rows)["arena"]["qualifies"])
        del arena["window_checks"], arena["window_declines"]
        self.assertEqual(verdict(rows)["decision"], "no confirmed live window admission")

    def test_reject_unpaired_and_changed_output(self):
        rows = trials()
        rows[2]["mi"]["files"]["a"] = "changed"
        with self.assertRaises(ValueError):
            verdict(rows)
        del rows[2]["mi"]
        with self.assertRaises(ValueError):
            verdict(rows)

    @patch.dict("os.environ", EFFECTCRAFT_PNG_ARENA_HEADROOM="1", EFFECTCRAFT_PNG_RGB_ARENA="1")
    def test_headroom_scope(self):
        from allocator_ab import measure

        with tempfile.TemporaryDirectory() as root:
            for fmt, channels in (("png", "rgb"), ("png", "rgba"), ("h264", "rgb")):
                for arm in ("stock", "mi", "arena"):
                    dest = Path(root) / f"{fmt}-{channels}-{arm}"
                    with patch("allocator_ab.subprocess.run", side_effect=InterruptedError) as run:
                        with self.assertRaises(InterruptedError):
                            measure("cli", arm, 123, "scene", fmt, channels, "cache", dest)
                    env = run.call_args.kwargs["env"]
                    enabled = (arm, fmt, channels) == ("arena", "png", "rgb")
                    self.assertEqual(env.get("EFFECTCRAFT_PNG_ARENA_HEADROOM"), "1" if enabled else None)
                    self.assertEqual(env.get("EFFECTCRAFT_PNG_RGB_ARENA"), "1" if arm == "arena" else None)

    def test_frozen_cold_and_repeat_with_matched_guard(self):
        calls = []

        def render(cmd, env, capture_output):
            mi = cmd[0].name == "mi"
            arena = "EFFECTCRAFT_PNG_RGB_ARENA" in env
            cache = cmd[cmd.index("--disk-cache") + 1]
            calls.append((cache, cache.exists()))
            cache.mkdir(exist_ok=True)
            if mi:
                self.assertEqual(env["EFFECTCRAFT_SYSTEM_PEAK_KIB"], "123")
            self.assertEqual("--peak-rss" in cmd, not mi)
            cmd[-1 if mi else -2].write_bytes(b"identical")
            memory = dict(allocator="mimalloc" if mi else "system", metric="linux_process_vm_hwm",
                          status="within_limit" if mi else "baseline", peak_kib=123,
                          system_peak_kib=123, telemetry_lost=False)
            return SimpleNamespace(returncode=0, stderr=b"png_rgb_arena hits=3 idle_bytes=0 window_checks=4 window_declines=1\n" if arena else b"",
                                   stdout=json.dumps(dict(memory=memory, rendered=[dict(timing=dict(frames=1))])))

        with tempfile.TemporaryDirectory() as root, patch("allocator_ab.subprocess.run", render):
            files = {}
            for name in ("stock", "mi", "scene"):
                path = Path(root) / name
                path.write_text(name)
                files[name] = (path, digest(path))
            project = files.pop("scene")[0]
            with patch("builtins.print") as output:
                result = run_case(files, project, "png", "rgb", 1)
            arena = json.loads(output.call_args.args[0])["pair"]["arena"]
            self.assertEqual((arena["window_checks"], arena["window_declines"]), (4, 1))
            self.assertEqual(result["iterative"]["decision"], "screen")
            self.assertEqual([warm for _, warm in calls], [False] * 3 + [True] * 3)
            self.assertEqual(len({path for path, _ in calls}), 3)
            files["stock"][0].write_text("different build")
            with self.assertRaisesRegex(ValueError, "changed"):
                run_case(files, project, "png", "rgb", 1)

    def test_prefer_qualifying_guarded_binary(self):
        rows = trials()
        for p in rows:
            p["mi"]["kib"] = 110
        self.assertEqual(verdict(rows)["decision"], "prefer guarded mimalloc")


if __name__ == "__main__":
    unittest.main()
