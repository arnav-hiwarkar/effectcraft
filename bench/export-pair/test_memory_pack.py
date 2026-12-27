import math
import unittest
from unittest.mock import patch

import memory_pack as pack


class MemoryPack(unittest.TestCase):
    def test_advice_failure_keeps_writable_mapping(self):
        with patch.object(pack.mmap, "mmap") as alloc:
            alloc.return_value.madvise.side_effect = OSError("unsupported")
            mapping, status = pack.arena(4096, True)
            self.assertIs(mapping, alloc.return_value)
            self.assertEqual(status, "fallback")

    def test_a_single_bad_scene_blocks_the_fast_corpus(self):
        good = [(1.2, 1.0, 1.0)] * len(pack.CASES)
        self.assertFalse(pack.verdict(good)["kill"])
        for bad in [(1.2, 0.97, 1.0), (1.2, 1.0, 1.11)]:
            self.assertTrue(pack.verdict(good[:-1] + [bad])["kill"])
        self.assertTrue(pack.verdict([(1.09, 1, 1)] * len(good))["kill"])
        with self.assertRaises(ValueError):
            pack.verdict(good[:-1])

    def test_invalid_evidence_cannot_win(self):
        base = dict(render_s=1, wall_s=2, process_s=3, max_rss_kib=100,
                    video={}, frames_sha256=["a"], file_sha256="a")
        for bad in (dict(render_s=math.nan), dict(render_s=3), dict(max_rss_kib=0),
                    dict(file_sha256="b"), dict(frames_sha256=["b"])):
            with self.assertRaises(ValueError):
                pack.score([(base, dict(base, **bad))])
