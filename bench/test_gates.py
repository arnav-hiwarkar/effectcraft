"""Fork CI smoke and negative controls. All temporary pixels are generated here."""

import hashlib
import subprocess
import tempfile
import unittest
from pathlib import Path

from corpus_gate import CLASSES, REPS, digest, summarize, validate
from movie_gate import Rejected, inspect_movie
from rate_gate import compare, diagnose, point


class Movie(unittest.TestCase):
    def test_decode_and_reject_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw = root / "source.yuv"
            movie = root / "clip.mkv"
            # Own limited-range pattern, with Y starting at studio black and
            # neutral chroma. The one-code shift below stays in that range.
            # A lossless encoder reconstructs exactly this input across RAPs.
            pixels = b"".join(bytes([16 + i]) * (64 * 64) + bytes([128]) * 2048
                              for i in range(12))
            raw.write_bytes(pixels)
            audio = root / "tone.pcm"
            audio.write_bytes(b"\x00\x20\x00\xe0" * 1920)
            subprocess.run([
                "ffmpeg", "-nostdin", "-v", "error", "-f", "rawvideo", "-pixel_format",
                "yuv420p", "-video_size", "64x64", "-framerate", "25", "-i", raw,
                "-f", "s16le", "-ar", "8000", "-ac", "1", "-i", audio,
                "-c:a", "flac", "-vf", "setsar=1", "-c:v", "ffv1", "-g", "3", "-color_range", "tv",
                "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace",
                "bt709", movie,
            ], check=True)
            plan = dict(codec_name="ffv1", width=64, height=64, frames=12, fps="25",
                        reference_color_range="tv", color_range="tv",
                        color_primaries="bt709", color_transfer="bt709",
                        color_space="bt709", sample_aspect_ratio="1:1", pix_fmt="yuv420p",
                        audio=dict(codec_name="flac", sample_rate="8000", start="0",
                                   channels=1, samples=3840))
            frames, _ = inspect_movie(movie, plan, raw, hashlib.sha256(pixels).hexdigest())
            with self.assertRaisesRegex(Rejected, "wrong reconstruction"):
                inspect_movie(movie, plan, raw, digest("other"))
            with self.assertRaisesRegex(Rejected, "audio duration"):
                inspect_movie(movie, dict(plan, audio=dict(plan["audio"], samples=3839)))
            self.assertNotEqual(frames[0], frames[-1])
            # The known one-code offset on every plane gives equal finite PSNR.
            shifted = root / "shifted.yuv"
            shifted.write_bytes(bytes(value + 1 for value in pixels))
            bad = dict(plan, mode="cq", run="123.1", scene="drift", reference=shifted.name,
                       reference_sha256=hashlib.sha256(pixels).hexdigest(),
                       base={"commit": "a"*40}, head={"commit": "b"*40})
            with self.assertRaisesRegex(Rejected, "reference mismatch"):
                diagnose(bad, root)
            sample = point(movie, shifted, plan)
            self.assertGreater(sample["video_bytes"], 0)
            self.assertLess(sample["video_bytes"], movie.stat().st_size)
            self.assertEqual(sample["y"], sample["u"])
            self.assertEqual(sample["v"], sample["u"])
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
        scenes = {name: dict(source=digest(name), source_width=64, source_height=64,
                             frames=12, width=64, height=64, fps="25", comp="Main",
                             format="h264", extension="mp4", codec_name="h264", options=[],
                             color_range="tv", color_primaries="bt709", color_transfer="bt709",
                             color_space="bt709", sample_aspect_ratio="1:1", audio=None,
                             media={}, pix_fmt="yuv420p", recon=dict.fromkeys(("base", "head"), digest("v")))
                  for name in CLASSES}
        for name in ("moving4k", "cards4k"):
            scenes[name].update(width=3840, height=2160, source_width=3840, source_height=2160)
        scenes["odd"].update(source_width=65)
        scenes["footage"].update(media={"clip.mp4": digest("source")},
                                 audio=dict(codec_name="aac", sample_rate="48000", channels=2,
                                            samples=23040, start="0"))
        scenes["alpha"].update(pix_fmt="yuva444p12le")
        scenes["deep"].update(pix_fmt="yuv420p10le")
        plan = dict(run="123.1", base=dict(commit="a"*40, binary=digest("base")),
                    head=dict(commit="b"*40, binary=digest("head")), scenes=scenes)
        manifest = validate(plan)
        for bad in (dict(fps=25.0), dict(options=["--out=unsafe"]), dict(options=["--project"])):
            with self.assertRaises(Rejected):
                validate(dict(plan, scenes=dict(scenes, title=dict(scenes["title"], **bad))))
        metric = dict(ns=100, kib=200, file=digest("f"), video=digest("v"), audio=digest(None))
        rows = [dict(manifest=manifest, scene=name, rep=rep, base=metric,
                     head=dict(metric, ns=110 if name == "fractal" else 50, file=digest("new")))
                for name in sorted(scenes) for rep in REPS]
        for row in rows:
            if row["scene"] == "footage":
                for side in ("base", "head"):
                    row[side] = dict(row[side], audio=digest("PCM"))
        report = summarize(plan, rows)
        self.assertGreater(report["speedup"]["geomean"], 1)
        self.assertLess(report["speedup"]["worst_ratio"], 1)
        self.assertEqual(report["speedup"]["worst_scene"], "fractal")
        self.assertTrue(report["scenes"]["fractal"]["changed_bytes"])
        for case in (rows[1:], rows + [rows[0]], rows[5:],
                     [dict(rows[0], manifest=digest("wrong"))] + rows[1:],
                     [dict(row, base=dict(row["base"], video=digest("wrong")),
                           head=dict(row["head"], video=digest("wrong"))) for row in rows],
                     [dict(rows[0], base=dict(metric, ns=float("nan")))] + rows[1:],
                     [dict(rows[0], head=dict(metric, audio=digest(42)))] + rows[1:]):
            with self.assertRaises(Rejected):
                summarize(plan, case)


class Rate(unittest.TestCase):
    def test_matched_rate_catches_frame_pop_and_known_shift(self):
        base = [dict(video_bytes=100 * 2**i, y=[30 + 2*i] * 100) for i in range(4)]
        shifted = [dict(row, video_bytes=row["video_bytes"] * 2) for row in base]
        result = compare(base, shifted, "y", 100)
        self.assertAlmostEqual(result["bd_rate_pct"], 100)
        self.assertAlmostEqual(result["worst_frame_delta_db"], -2)
        self.assertAlmostEqual(result["matched_video_bytes"][0], shifted[0]["video_bytes"])
        self.assertAlmostEqual(result["matched_video_bytes"][-1], base[-1]["video_bytes"])

        pop = [dict(row, y=row["y"].copy()) for row in base]
        pop[2]["y"][47] -= 3
        result = compare(base, pop, "y", 100)
        self.assertEqual(result["worst_frame"], 47)
        self.assertAlmostEqual(result["worst_frame_delta_db"], -3)
        self.assertLess(result["bd_rate_pct"], 1)

        for bad in (base[:3], list(reversed(base)), base[:3] + [base[2]],
                    [dict(row, y=[v+10 for v in row["y"]]) for row in base],
                    [dict(row, video_bytes=row["video_bytes"] * 100) for row in base],
                    [dict(base[0], y=[float("inf")]*100)] + base[1:]):
            with self.assertRaises(Rejected):
                compare(base, bad, "y", 100)


if __name__ == "__main__":
    unittest.main()
