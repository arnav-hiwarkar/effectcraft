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
