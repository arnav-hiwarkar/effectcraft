"""Synthetic crossover trials and reducer output, no device required."""
import unittest

from hardware_rd import curves, point


class HardwareRD(unittest.TestCase):
    def test_every_repetition_must_match_the_scored_movie_and_provider(self):
        rows = [dict(movie_sha256="a", renderer_identity="cpu", frames=30, choice="live",
                     encoder="a", probe={"key": 1}, wall_us=i) for i in range(1, 11)]
        self.assertLess(point(rows), max(r["wall_us"] for r in rows))
        for key in ("probe", "movie_sha256", "renderer_identity"):
            with self.assertRaises(ValueError):
                point(rows[:5] + [dict(rows[5], **{key: "changed"})] + rows[6:])
        with self.assertRaises(ValueError):
            point(rows[:-1])

    def test_mean_cannot_hide_a_slow_tail_or_chroma_rate_loss(self):
        lines = [f"{name} 20 40 -1 0 12 11" for name in ("Y", "U", "V", "VMAF", "VMAF-worst-5pct")]
        self.assertTrue(curves("\n".join(lines))["tenfold_across_curves"])
        lines[-1] = "VMAF-worst-5pct 20 40 -1 0 12 0.8"
        lines[2] = "V 20 40 3 4 12 11"
        report = curves("\n".join(lines))
        self.assertFalse(report["tenfold_across_curves"])
        self.assertEqual(set(report["hold"]), {"V", "VMAF-worst-5pct"})
        with self.assertRaises(ValueError):
            curves("\n".join(lines[:-1]))
