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
        metrics = {"Y": {"bd_pct": -5}, "VMAF-worst-5pct": {"bd_pct": 0}}
        self.assertEqual(sse.verdict(times, metrics)["verdict"], "candidate")
        metrics["VMAF-worst-5pct"]["bd_pct"] = 0.01
        self.assertEqual(sse.verdict(times, metrics)["verdict"], "kill")
        metrics["VMAF-worst-5pct"]["bd_pct"] = 0
        times[100] = (129, 100)
        self.assertEqual(sse.verdict(times, metrics)["verdict"], "kill")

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
