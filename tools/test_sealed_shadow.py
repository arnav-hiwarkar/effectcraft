"""Run with python3 -m unittest test_sealed_shadow (FFmpeg with libx264)."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class Shadow(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.host = dict(idle=True, foreground=False, external_power=True,
                         spare_memory=512 << 20, spare_disk=64 << 20,
                         generation=2, current=2, frames=5, provider="software")
        self.paths = []
        for name in ("donor", "fresh_a", "fresh_b"):
            path = self.root / (name + ".mp4")
            self.paths.append(path)
            self.host[name] = dict(attempt=name, picture="a"*64, recipe="b"*64,
                                   provider_id="c"*64, generation=2, bypass=True)
            self.render(name)

    def render(self, name, wrong=False):
        path = self.root / (name + ".mp4")
        source = "color=black:s=64x64:r=5:d=1"
        if wrong:
            source += ",negate=enable='eq(n,2)'"
        audio = ["-f", "lavfi", "-i", "sine=d=1"] if name == "donor" else []
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", source,
                        *audio, "-c:v", "libx264", "-qp", "0", path], check=True)
        self.host[name]["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()

    def check(self, code, message, snapshot=None):
        receipt = self.root / "host.json"
        receipt.write_text(snapshot if snapshot is not None else json.dumps(self.host))
        result = subprocess.run([sys.executable, Path(__file__).with_name("sealed_shadow.py"),
                                 receipt, *self.paths], capture_output=True, text=True)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertIn(message, result.stdout)

    def test_audio_only_then_wrong_frame(self):
        self.check(0, "shadow match")
        self.render("donor", wrong=True)
        self.check(1, "donor frame mismatch at ordinal 2")
        self.host["donor"]["picture"] = "d"*64
        self.check(2, "identity miss")
        self.render("fresh_b", wrong=True)
        self.check(1, "control frame mismatch at ordinal 2")

    def test_same_pixels_changed_packet(self):
        output = self.paths[0]
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", self.paths[1],
                        "-c", "copy", "-bsf:v", "filter_units=remove_types=6",
                        output], check=True)
        self.host["donor"]["sha256"] = hashlib.sha256(output.read_bytes()).hexdigest()
        self.check(1, "donor packet mismatch")

    def test_conflicting_bypass_evidence(self):
        self.host["fresh_b"]["bypass"] = False
        snapshot = json.dumps(self.host).replace(
            '"bypass": false', '"bypass": false, "bypass": true')
        self.check(1, "duplicate receipt field: bypass", snapshot)

    def test_donor_generation(self):
        donor = self.host["donor"]
        for value in (1, 3, 2.0):
            with self.subTest(generation=value):
                donor["generation"] = value
                self.check(1, "unbound capture generation")
        del donor["generation"]
        self.check(1, "unbound capture generation")

    def test_refusals(self):
        for key, value in dict(idle=False, foreground=True, current=3, external_power=False,
                               spare_memory=0, spare_disk=0, frames=True).items():
            original = self.host[key]
            self.host[key] = value
            self.check(2, "ineligible")
            self.host[key] = original
        self.host["fresh_b"]["bypass"] = False
        self.check(1, "unbound")
        self.host["fresh_b"]["bypass"] = True
        self.paths[0].write_bytes(b"changed")
        self.check(1, "changed since capture")
        self.paths[0] = self.paths[1]
        self.check(1, "aliased")
