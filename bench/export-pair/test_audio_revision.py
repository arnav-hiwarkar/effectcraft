"""Exercise actual mux fallbacks with generated media, no retained fixtures."""
from pathlib import Path
import tempfile
import unittest

from audio_revision import deliver, digest, ffmpeg, verify


class AudioRevision(unittest.TestCase):
    def test_same_size_edits_and_damaged_prior_require_one_fresh_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ffmpeg(root, "-f", "lavfi", "-i", "color=s=64x64:r=30:d=1",
                   "-c:v", "libx264", "-bf", "0", "clip.mp4")
            (root / "cuts.txt").write_text("file clip.mp4\n")
            pcm = root / "mix.wav"
            ffmpeg(root, "-f", "lavfi", "-i", "sine=r=48000:d=1", "-ac", "2", pcm)
            prior = deliver(root, "prior.mp4")
            seed = digest(pcm), prior["sha256"]
            hit = deliver(root, "hit.mp4", seed)
            self.assertEqual(hit["route"], "whole-track")
            self.assertEqual(hit["sha256"], prior["sha256"])
            verify(root / "hit.mp4", 1)

            original = pcm.read_bytes()
            pcm.write_bytes(original[:-48000] + bytes(48000))
            edit = deliver(root, "edit.mp4", seed)
            self.assertEqual(edit["route"], "changed-mix")
            self.assertNotEqual(edit["sha256"], prior["sha256"])
            self.assertEqual(edit["sha256"], deliver(root, "reference.mp4")["sha256"])

            pcm.write_bytes(original)
            with (root / "prior.mp4").open("r+b") as movie:
                movie.write(b"broken")
            recovered = deliver(root, "recovered.mp4", seed)
            self.assertEqual(recovered["route"], "invalid-prior")
            self.assertEqual(recovered["sha256"], prior["sha256"])
