import random
import unittest

from apv_cache import pack_alpha, unpack_alpha


class Alpha(unittest.TestCase):
    def test_reverse_seek_preserves_coverage_and_noise(self):
        planes = [bytes(4096), b"\xff" * 4096, bytes(range(256)) * 16,
                  random.Random(99).randbytes(4096)]
        records = list(map(pack_alpha, planes))
        for i in (3, 1, 2, 0, 2):
            self.assertEqual(unpack_alpha(records[i], 4096), planes[i])
            self.assertLessEqual(len(records[i]), len(planes[i]) + 1)

    def test_reject_partial_extra_and_wrong_size(self):
        record = pack_alpha(b"abcd" * 1024)
        for bad in (record[:-1], record + b"x", b"?"):
            with self.assertRaises(ValueError):
                unpack_alpha(bad, 4096)
        with self.assertRaises(ValueError):
            unpack_alpha(record, 4095)


class Matching(unittest.TestCase):
    def test_faster_but_larger_or_lossier_does_not_hide_slow_match(self):
        from apv_probe import verdict
        base = dict(bytes=100, mse=2, total=3, write=2, read=1)
        fast = dict(base, qp=20, total=1)
        rejected = [dict(fast, mse=3), dict(fast, bytes=106)]
        self.assertEqual(verdict(base, rejected)["status"], "unmatched")
        slow = dict(fast, bytes=105, total=4)
        self.assertEqual(verdict(base, [*rejected, slow])["status"], "slower")


    def test_repeated_reads_can_reverse_write_win(self):
        from apv_probe import verdict
        base = dict(bytes=100, mse=2, total=5, write=4, read=1)
        result = verdict(base, [dict(base, qp=10, total=3, write=1, read=2)])
        self.assertGreater(result["speed"], 1)
        self.assertLess(result["modelled_speed_ten_reads"], 1)
