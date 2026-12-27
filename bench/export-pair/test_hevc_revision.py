"""Original synthetic picture identities. No codec or media fixtures required."""
import unittest

from hevc_revision import EDITS, LENGTH, SEED, verify


def hashes(shots):
    return [(scene, offset) for scene in shots for offset in range(LENGTH)]


class RevisionOracle(unittest.TestCase):
    def test_one_stale_interior_picture_kills_an_otherwise_correct_splice(self):
        shots = EDITS["boundary"]
        original, fresh = hashes(SEED), hashes(shots)
        replay = fresh.copy()
        index = next(i for i, (a, b) in enumerate(zip(original, fresh)) if a != b) + 1
        replay[index] = original[index]
        with self.assertRaisesRegex(ValueError, f"frame {index} differs"):
            verify(shots, original, fresh, replay)

    def test_matching_arms_cannot_hide_an_ignored_edit_or_truncation(self):
        original = hashes(SEED)
        shots = EDITS["global"]
        fresh = hashes(shots)
        verify(shots, original, fresh, fresh)
        for broken in (original, fresh[:-1]):
            with self.assertRaises(ValueError):
                verify(shots, original, broken, broken)
