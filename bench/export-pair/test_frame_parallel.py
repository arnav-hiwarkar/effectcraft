import unittest

import frame_parallel as fp


def samples():
    for case, rep, cap in fp.schedule():
        hashes = ["still"] * case[-1] if case[0] in fp.STATIC else list(range(case[-1]))
        yield dict(case=case, rep=rep, cap=cap, threads=4, sha256="stock", size=100,
                   frames_sha256=hashes, video="raw", max_rss_kib=100,
                   render_s=1 if cap == 2 else 2, wall_s=3, process_s=4)


class FrameScreen(unittest.TestCase):
    def test_serial_win_cannot_hide_default_loss_or_peak_growth(self):
        rows = list(samples())
        self.assertFalse(fp.killed(fp.compare(rows)))
        for row in rows:
            if row["cap"] is None:
                row["render_s"] = 0.8
        self.assertTrue(fp.killed(fp.compare(rows)))
        rows = list(samples())
        rows[1]["max_rss_kib"] *= 2
        self.assertTrue(fp.killed(fp.compare(rows)))

    def test_mismatched_or_missing_controls_never_score(self):
        rows = list(samples())
        with self.assertRaises(ValueError):
            fp.compare(rows[:-1])
        for change in (dict(cap=None), dict(sha256="other"), dict(max_rss_kib=fp.RSS_KIB + 1),
                       dict(render_s=float("nan")), dict(size=101),
                       dict(frames_sha256=list(reversed(rows[0]["frames_sha256"])))):
            with self.subTest(change=change), self.assertRaises(ValueError):
                fp.compare([rows[0] | change, *rows[1:]])
