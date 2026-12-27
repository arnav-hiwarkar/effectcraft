import tempfile
import unittest
from pathlib import Path

from avc_cuts import FPS, admit, census, deliver, digest


class AvcCutsTest(unittest.TestCase):
    def test_adjacent_partial_shots_are_not_a_donor(self):
        self.assertEqual(census([(0, 1), (1, FPS)])["copied"], 0)
        self.assertEqual(census([(1, 3 * FPS - 1)])["copied"], FPS)
        self.assertEqual(census([(FPS, 2 * FPS), (0, FPS)])["copied"], 2 * FPS)

    def test_matching_dimensions_do_not_authorize_a_changed_picture(self):
        entry = dict(width=960, height=540, color_space="bt709", extradata_hash="original")
        for change in (dict(color_space="bt2020nc"), dict(extradata_hash="changed")):
            with self.assertRaisesRegex(ValueError, "description"):
                admit(entry, entry | change)
        with self.assertRaisesRegex(ValueError, "transform"):
            deliver(Path("."), "copy", 0, entry, None, transform="hflip")

    def test_replacement_declines_before_any_mux_or_bridge(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            source = work / "source.mp4"
            source.write_bytes(b"before")
            original = digest(source)
            source.write_bytes(b"after!")
            for trim in (0, 6):
                with self.assertRaisesRegex(ValueError, "source changed"):
                    deliver(work, "copy", trim, {}, original)
                self.assertEqual(list(work.iterdir()), [source])
