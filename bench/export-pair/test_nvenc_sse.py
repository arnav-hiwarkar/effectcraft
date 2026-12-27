import argparse
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import nvenc_sse as sse


class Scenes(unittest.TestCase):
    def test_unbalanced_schedule_preserves_presentation_order(self):
        args = argparse.Namespace(size=(64, 32), frames=15, cuts=[2, 12], workers=2,
                                  reference=Path("source"))
        scenes = sse.plan(args.frames, args.cuts, args.workers)

        def run(cmd, **kwargs):
            if "-skip_initial_bytes" in cmd:
                offset = int(cmd[cmd.index("-skip_initial_bytes") + 1])
                start, leftover = divmod(offset, 64 * 32 * 3 // 2)
                self.assertEqual(leftover, 0)
                count = int(cmd[cmd.index("-frames:v") + 1])
                cmd[-1].write_bytes(bytes(range(start, start + count)))
            else:
                stream = cmd[cmd.index("-i") + 1]
                self.assertEqual(stream.read_bytes(), bytes(range(args.frames)))

        packets = [{"flags": "K" if i in [0, *args.cuts] else "_"} for i in range(args.frames)]
        with tempfile.TemporaryDirectory() as td, patch.object(sse.subprocess, "run", run), patch.object(
                sse.subprocess, "check_output", return_value=sse.json.dumps(dict(packets=packets))):
            sse.trial(args, 3000, "head", scenes, Path(td))

    def test_invalid_or_insufficient_scenes(self):
        for cuts in ([0], [1, 1], [10], [8, 3], [-1], []):
            with self.assertRaises(ValueError):
                sse.plan(10, cuts, 2)
        with self.assertRaises(ValueError):
            sse.plan(10, [5], 3)

    def test_one_slow_target_or_tail_loss_vetoes_fast_mean(self):
        times = {100: (130, 100), 200: (250, 100)}
        metrics = {"Y": {"bd_pct": -5, "mean_speed": 2, "worst_speed": 1.5},
                   "VMAF-worst-5pct": {"bd_pct": 0, "mean_speed": 2, "worst_speed": 1.5}}
        self.assertEqual(sse.verdict(times, metrics)["verdict"], "candidate")
        metrics["VMAF-worst-5pct"]["bd_pct"] = 0.01
        self.assertEqual(sse.verdict(times, metrics)["verdict"], "kill")
        metrics["VMAF-worst-5pct"]["bd_pct"] = 0
        times[100] = (129, 100)
        self.assertEqual(sse.verdict(times, metrics)["verdict"], "kill")

    def test_matched_quality_dip_vetoes_fast_same_target_ladder(self):
        times = {rate: (160, 100) for rate in (1000, 2000, 4000, 8000)}
        metrics = sse.curves("\n".join(
            f"{name} 30 40 -2 0 1.5 1.30"
            for name in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct")))["curves"]
        self.assertEqual(sse.verdict(times, metrics)["verdict"], "candidate")
        metrics["VMAF"]["worst_speed"] = 1.29
        result = sse.verdict(times, metrics)
        self.assertEqual(result["verdict"], "kill")
        self.assertEqual(result["slow_at_quality"], ["VMAF"])

    def test_rejects_extra_sync_or_nondeterministic_repeat_before_scoring(self):
        with tempfile.TemporaryDirectory() as td:
            args = argparse.Namespace(receipt=Path(td) / "report", kbps=[500])
            for sync, fingerprint in (([0, 2, 4], "b"), ([0, 4], "c")):
                def trial(args, rate, arm, scenes, root):
                    path = root / "movie.mp4"
                    path.touch()
                    return 100, path, next(hashes), next(keys)

                hashes = iter(["a", "b", fingerprint])
                keys = iter([[0, 4], [0, 4], sync])
                with patch.object(sse, "trial", trial), self.assertRaisesRegex(ValueError, "keyframe|unstable"):
                    sse.measure(args, [], lambda **row: None)

    def test_scene_bytes_and_quality_share_display_boundaries(self):
        packets = [dict(type="packet", pts=i * 512, size=str(size), flags="K" if i < 2 else "_")
                   for i, size in enumerate((10, 30, 20))]
        frames = [dict(type="frame", pts=i * 512, key_frame=int(i < 2)) for i in range(3)]
        probe = dict(streams=[dict(time_base="1/15360")], packets_and_frames=packets + frames)
        result = dict(video_bytes=60, vmaf_frames=[95, 60, 90], luma_sse=[1, 12, 4])

        def scores():
            return sse.scene_scores(probe, sse.plan(3, [1], 2), [0, 1], result)

        first, second = scores()
        self.assertEqual(first["video_bytes"] + second["video_bytes"], result["video_bytes"])
        self.assertEqual(second["first_vmaf"], 60)
        self.assertEqual(second["mean_vmaf"], 75)
        self.assertEqual(second["luma_sse"], 16)
        self.assertEqual(second["video_bytes"], 50)
        for rows in (packets, frames):
            rows[1]["pts"], rows[2]["pts"] = 1024, 512
            with self.assertRaisesRegex(ValueError, "presentation order"):
                scores()
            rows[1]["pts"], rows[2]["pts"] = 512, 1024
        frames[1]["key_frame"] = 0
        with self.assertRaisesRegex(ValueError, "keyframe"):
            scores()
        frames[1]["key_frame"] = 1
        packets[1]["size"] = "29"
        with self.assertRaisesRegex(ValueError, "payload"):
            scores()

    def test_same_elementary_stream_different_mux_cannot_reuse_score(self):
        with tempfile.TemporaryDirectory() as td:
            args = argparse.Namespace(receipt=Path(td) / "report", kbps=[500])
            contents = iter([b"base", b"head", b"changed head"])

            def trial(args, rate, arm, scenes, root):
                path = root / "movie.mp4"
                path.write_bytes(next(contents))
                return 100, path, "same", [0, 4]

            with patch.object(sse, "trial", trial), self.assertRaisesRegex(ValueError, "unstable"):
                sse.measure(args, [], lambda **row: None)
