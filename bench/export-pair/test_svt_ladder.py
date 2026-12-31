from pathlib import Path
import struct
import tempfile
import unittest

import svt_ladder as s


def point(size, db, cpu=1.0):
    return dict(bytes=size, quality=dict.fromkeys("yuv", db), cpu_s=cpu, wall_s=cpu)


BASE = [point(8000, 44), point(4000, 40), point(2000, 36), point(1000, 32)]


def scaled(size, cpu=1.0):
    return [point(p["bytes"] * size, p["quality"]["y"], cpu) for p in BASE]


def judged(*heads):
    row = s.summarize({str(i): {"offline": BASE, "x": h} for i, h in enumerate(heads)}, "x")
    return row, s.verdict(row)


class Ladder(unittest.TestCase):
    def test_equal_quality_and_equal_size_agree(self):
        got = s.compare(BASE, scaled(.5), "y")
        self.assertAlmostEqual(got["size_pct"], -50, places=6)
        self.assertAlmostEqual(got["equal_size_db"], 4, places=6)

    def test_fewer_bytes_at_lower_quality_is_not_a_saving(self):
        # The same curve sampled at coarser quantisers: smaller files, no gain.
        head = [point(5657, 42), point(2828, 38), point(1414, 34)]
        self.assertAlmostEqual(s.compare(BASE, head, "y")["size_pct"], 0, places=1)

    def test_one_bad_scene_kills_a_good_mean(self):
        row, why = judged(scaled(.5), scaled(.5), scaled(1.1))
        self.assertLess(row["size_pct_geomean"], -5)
        self.assertEqual(row["size_pct_worst"][0], "2")
        self.assertTrue(why.startswith("kill"), why)

    def test_disjoint_quality_is_held_not_scored(self):
        _, why = judged(scaled(.5), [point(9, 10), point(8, 9), point(7, 8)])
        self.assertTrue(why.startswith("hold: no common"), why)

    def test_speed_alone_passes_only_without_a_size_cost(self):
        self.assertEqual(judged(scaled(1, cpu=.5))[1], "review")
        self.assertNotEqual(judged(scaled(1.03, cpu=.5))[1], "review")

    def test_chroma_loss_vetoes_a_luma_gain(self):
        head = scaled(.5)
        for p, b in zip(head, BASE):
            p["quality"] = dict(p["quality"], u=b["quality"]["u"] - 8)
        self.assertTrue(judged(head)[1].startswith("kill"))

    def test_missing_chroma_cannot_clear_a_recipe(self):
        head = scaled(.5)
        for p in head:
            p["quality"]["v"] = 20
        self.assertTrue(judged(head)[1].startswith("hold"))

    def test_packet_count_alone_does_not_prove_picture_order(self):
        with tempfile.TemporaryDirectory() as work:
            movie = Path(work) / "out.ivf"
            def write(times):
                header = struct.pack("<4sHH4sHHIIII", b"DKIF", 0, 32, b"AV01", 16, 16, 30, 1, 3, 0)
                movie.write_bytes(header + b"".join(struct.pack("<IQ", 1, t) + b"x" for t in times))
            write([0, 1, 2])
            self.assertEqual(s.ivf_payload(movie, 3), 3)
            for times in ([0, 2, 1], [1, 2, 3], [0, 1, 1, 2], [0, 1]):
                write(times)
                with self.assertRaises(RuntimeError):
                    s.ivf_payload(movie, 3)

    def test_pictures_are_paired_by_position(self):
        # Three flat pictures; the decode is off by one level in each.
        source = b"".join(bytes([v]) * 24 for v in (10, 90, 200))
        near = b"".join(bytes([v + 1]) * 24 for v in (10, 90, 200))
        self.assertGreater(min(s.picture_psnr(source, near, 4, 4).values()), 48)
        self.assertLess(max(s.picture_psnr(source, near[24:] + near[:24], 4, 4).values()), 10)
        with self.assertRaises(ValueError):
            s.picture_psnr(source, near[24:], 4, 4)

    def test_shards_are_judged_together_and_only_under_one_setup(self):
        def shard(name, head, **changed):
            return s.report(dict(arms={"offline": {}, "x": {}}, build="a", **changed), {name: {"offline": BASE, "x": head}})
        good, bad = shard("a", scaled(.5)), shard("b", scaled(1.1))
        self.assertTrue(s.merge([good, bad])["summary"]["x"]["verdict"].startswith("kill"))
        for other in (good, {**bad, "build": "b"}):
            with self.assertRaises(ValueError):
                s.merge([good, other])


if __name__ == "__main__":
    unittest.main()
