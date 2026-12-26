"""Fork CI smoke and negative controls. All temporary pixels are generated here."""

import subprocess
import tempfile
import unittest
from pathlib import Path

from corpus_gate import CLASSES, REPS, digest, summarize, validate
from movie_gate import Rejected, inspect_movie


class Movie(unittest.TestCase):
    def test_decode_and_reject_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw = root / "source.yuv"
            movie = root / "clip.mkv"
            # Own 12-frame pattern with distinct RAPs. A lossless encoder reconstructs
            # exactly its input, providing an oracle independent of our decode.
            pixels = b"".join(bytes([16 + i]) * (64 * 64) + bytes([128]) * 2048
                              for i in range(12))
            raw.write_bytes(pixels)
            subprocess.run([
                "ffmpeg", "-nostdin", "-v", "error", "-f", "rawvideo", "-pixel_format",
                "yuv420p", "-video_size", "64x64", "-framerate", "25", "-i", raw,
                "-vf", "setsar=1", "-c:v", "ffv1", "-g", "3", "-color_range", "tv",
                "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace",
                "bt709", movie,
            ], check=True)
            plan = dict(codec_name="ffv1", width=64, height=64, frames=12, fps="25",
                        color_range="tv", color_primaries="bt709", color_transfer="bt709",
                        color_space="bt709", sample_aspect_ratio="1:1", pix_fmt="yuv420p",
                        audio=None)
            frames, _ = inspect_movie(movie, plan, raw)
            self.assertNotEqual(frames[0], frames[-1])
            raw.write_bytes(bytes([pixels[0] + 1]) + pixels[1:])
            with self.assertRaisesRegex(Rejected, "reconstruction mismatch at frame 0"):
                inspect_movie(movie, plan, raw)
            with self.assertRaisesRegex(Rejected, "video color_range"):
                inspect_movie(movie, dict(plan, color_range="pc"))
            with self.assertRaisesRegex(Rejected, "frame count"):
                inspect_movie(movie, dict(plan, frames=13))
            movie.write_bytes(movie.read_bytes()[:len(movie.read_bytes()) // 2])
            with self.assertRaises((Rejected, subprocess.CalledProcessError)):
                inspect_movie(movie, plan)


class Aggregate(unittest.TestCase):
    def test_incomplete_or_mixed_pairs_cannot_hide_regression(self):
        scenes = {name: dict(source=digest(name), frames=12, width=64, height=64,
                             pix_fmt="yuv420p", recon={"base": digest(1), "head": digest(2)})
                  for name in CLASSES}
        scenes["4k"].update(width=3840, height=2160)
        scenes["odd"].update(width=65)
        scenes["alpha"].update(pix_fmt="yuva444p12le")
        scenes["10-bit"].update(pix_fmt="yuv420p10le")
        plan = dict(run="123.1", base=dict(commit="a"*40, binary=digest("base")),
                    head=dict(commit="b"*40, binary=digest("head")), scenes=scenes)
        manifest = validate(plan)
        metric = dict(ns=100, kib=200, file=digest("f"), video=digest("v"), audio=digest(None))
        rows = [dict(manifest=manifest, scene=name, rep=rep, base=metric,
                     head=dict(metric, ns=110 if name == "fractal" else 50, file=digest("new")))
                for name in sorted(scenes) for rep in REPS]
        report = summarize(plan, rows)
        self.assertGreater(report["speedup"]["geomean"], 1)
        self.assertLess(report["speedup"]["worst_ratio"], 1)
        self.assertEqual(report["speedup"]["worst_scene"], "fractal")
        self.assertTrue(report["scenes"]["fractal"]["changed_bytes"])
        for case in (rows[1:], rows + [rows[0]], rows[5:],
                     [dict(rows[0], manifest=digest("wrong"))] + rows[1:],
                     [dict(rows[0], base=dict(metric, ns=float("nan")))] + rows[1:],
                     [dict(rows[0], head=dict(metric, audio=digest(42)))] + rows[1:]):
            with self.assertRaises(Rejected):
                summarize(plan, case)


if __name__ == "__main__":
    unittest.main()
