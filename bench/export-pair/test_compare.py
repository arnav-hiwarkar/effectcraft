"""Checks for false speedups caused by incomplete pairs or silent output changes."""
import unittest

from compare import SMOKE, summarize


class Pairs(unittest.TestCase):
    def setUp(self):
        self.case = SMOKE[0]
        self.base = dict(case=self.case, rep=0, threads=4, wall_s=1.0, video={"pix_fmt": "rgb24"},
                         frames_sha256=list("abcd"), file_sha256="abc", binary="base", sha256="x")
        self.head = dict(self.base, binary="stock", sha256="y", wall_s=0.01)

    def verdict(self, *rows):
        (result,) = summarize(rows, [self.case], "base", "stock", 1)
        return result[1:]

    def test_changed_container_is_distinct_from_changed_picture(self):
        status, samples = self.verdict(self.base, dict(self.head, file_sha256="other"))
        self.assertEqual(status, "PIXEL_MATCH")
        self.assertTrue(samples)
        for diff in (dict(frames_sha256=list("abce")), dict(frames_sha256=list("abc")),
                     dict(video={"pix_fmt": "argb"})):
            self.assertEqual(self.verdict(self.base, dict(self.head, **diff)), ("DECODE_CHANGED", None))

    def test_disappearing_motion_cannot_win_even_if_both_binaries_agree(self):
        rows = [dict(x, frames_sha256=["x"] * 4) for x in (self.base, self.head)]
        self.assertEqual(self.verdict(*rows), ("STATIC_OUTPUT", None))

    def test_require_distinct_complete_process_pairs(self):
        self.assertEqual(self.verdict(self.base), ("INCOMPLETE", None))
        self.assertEqual(self.verdict(self.base, dict(self.head, error="timeout")), ("INCOMPLETE", None))
        for others in ([self.head, self.head], [dict(self.head, threads=2)], [dict(self.head, sha256="x")]):
            with self.assertRaises(ValueError):
                self.verdict(self.base, *others)


if __name__ == "__main__":
    unittest.main()
