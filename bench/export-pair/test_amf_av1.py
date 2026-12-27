import unittest

import amf_av1 as trial


class Depth(unittest.TestCase):
    def test_no_implicit_downconvert(self):
        with self.assertRaisesRegex(ValueError, "NV12"):
            trial.amf_options(True, True, 10)

    def test_reject_8bit_and_reexpanded_8bit(self):
        stream = dict(codec_name="av1", width=trial.W, height=trial.H, time_base="1/30",
                      avg_frame_rate="30/1", pix_fmt="yuv420p10le")
        packets = [dict(pts=i, size=42, duration=1, flags="K" if not i else "")
                   for i in range(trial.N)]
        info = dict(streams=[stream], packets=packets)
        y = trial.sentinel()
        trial.verify_depth(info, y.tobytes())
        for bad in (y >> 2 << 2, y[::-1], y[:-1]):
            with self.assertRaises(ValueError):
                trial.verify_depth(info, bad.tobytes())
        # Dither just one frame onto the 8-bit grid while preserving its
        # exact half-frame means. Every fourth bright pixel gains four codes.
        dithered = y.copy()
        bright = dithered[-1, :trial.H, :trial.W//2]
        bright[:] = 512
        bright[:, ::4] = 516
        with self.assertRaisesRegex(ValueError, "bright"):
            trial.verify_depth(info, dithered.tobytes())
        stream["pix_fmt"] = "yuv420p"
        with self.assertRaisesRegex(ValueError, "native"):
            trial.verify_depth(info, y.tobytes())


class Sweep(unittest.TestCase):
    def test_chroma_regression_or_no_incremental_gain_kills(self):
        sw = {k: dict(bd_pct=-2, mean_speed=6) for k in ("Y", "U", "V")}
        b2 = {k: dict(bd_pct=-1) for k in sw}
        self.assertFalse(trial.losses(sw, b2))
        sw["V"]["bd_pct"] = .01
        sw["Y"]["mean_speed"] = 4.9
        b2["U"]["bd_pct"] = 0
        self.assertEqual(set(trial.losses(sw, b2)), set(sw))

    def test_chroma_interleaves_within_each_frame(self):
        with trial.tempfile.TemporaryDirectory() as td:
            src = trial.Path(td) / "i420"
            dst = trial.Path(td) / "nv12"
            src.write_bytes(b"abcdefghUuVvABCDEFGH1234")
            trial.pack_nv12(src, dst, 4, 2, 2)
            self.assertEqual(dst.read_bytes(), b"abcdefghUVuvABCDEFGH1324")

    def test_silent_noop_or_nondeterministic_encoder_cannot_supply_curves(self):
        from unittest.mock import patch
        from itertools import count

        with trial.tempfile.TemporaryDirectory() as td:
            root = trial.Path(td)
            src = root / "source"
            src.write_bytes(bytes(12))
            job = trial.argparse.Namespace(size=(4, 2), frames=1, kbps=[100, 200], reference=src)
            for message, values in (("indistinguishable", iter([0] * 20)), ("unstable", count())):
                def fake_encode(source, movie, *args):
                    movie.write_bytes(bytes([next(values)]))

                with trial.tempfile.TemporaryDirectory() as d, patch.object(trial, "encode", fake_encode), \
                        patch.object(trial, "score", return_value=dict(video_bytes=1, quality=[30]*5)):
                    with self.assertRaisesRegex(ValueError, message):
                        trial.sweep(job, None, trial.Path(d), lambda **row: None)

    def test_scored_movie_must_match_timed_repeats(self):
        from unittest.mock import patch

        def encode(source, movie, *args):
            movie.write_bytes(movie.stem.encode())

        def score(movie, *args):
            if movie.stem == "b2_caq":
                movie.write_bytes(b"replacement")
            return dict(video_bytes=1, quality=[30] * 5)

        good = {key: dict(bd_pct=-1, mean_speed=6)
                for key in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct")}
        with trial.tempfile.TemporaryDirectory() as td, patch.object(trial, "encode", encode), \
                patch.object(trial, "score", score), patch.object(trial, "compare", return_value=good):
            root = trial.Path(td)
            src = root / "source"
            src.write_bytes(bytes(12))
            job = trial.argparse.Namespace(size=(4, 2), frames=1, kbps=[100, 200, 300, 400], reference=src)
            with self.assertRaisesRegex(ValueError, "b2_caq movie changed"):
                trial.sweep(job, None, root, lambda **row: None)
