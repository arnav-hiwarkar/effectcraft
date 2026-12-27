import tempfile
import unittest
from pathlib import Path

from avc_native import bitstream, verify
from x265_splice import ffmpeg, frame_hashes


class NativeCuts(unittest.TestCase):
    def test_a_slipped_shot_or_wrong_receipt_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            ffmpeg(work, "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=30", "-frames:v", "30",
                   "-c:v", "libx264", "-g", "10", "-bf", "0", "-sc_threshold", "0", "donor.mp4")
            entry, packets, _ = bitstream(work, "donor.mp4", 30)
            donor = dict(entry=entry, packets=packets, pictures=frame_hashes(work, "donor.mp4"))
            # A display-closed tail: seven of the first ten pictures.
            ffmpeg(work, "-i", "donor.mp4", "-c", "copy", "-frames:v", "7", "cut.mp4")
            self.assertEqual(verify(work, "cut.mp4", donor, list(range(7)), 7), list(range(7)))
            for indices, receipt in ((range(1, 8), 7), (range(7), 6)):
                with self.assertRaisesRegex(ValueError, "receipt says"):
                    verify(work, "cut.mp4", donor, list(indices), receipt)


if __name__ == "__main__":
    unittest.main()
