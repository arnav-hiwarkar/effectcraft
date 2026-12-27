"""Prevent a stock or ambiguous build from being labelled as patched."""
import json
from pathlib import Path
import unittest

from build_patched_cli import artifacts


def event(path, name="craft_video", binary=None):
    return json.dumps({"reason": "compiler-artifact", "manifest_path": path,
                       "target": {"name": name, "kind": ["bin" if binary else "lib"]},
                       "executable": binary})


class Provenance(unittest.TestCase):
    staged = "staged/crates/video/Cargo.toml"
    stock = "checkouts/crates/video/Cargo.toml"
    cli = event("cli/Cargo.toml", "effectcraft-cli", "release/effectcraft-cli")

    def test_cli_may_follow_duplicate_cached_events(self):
        events = [event(self.staged)] * 2 + [self.cli, '{"reason":"build-finished"}']
        binary, staged = artifacts(events, Path(self.staged))
        self.assertEqual(binary, Path("release/effectcraft-cli").resolve())
        self.assertEqual(len(staged["crates/video/Cargo.toml"]), 1)

    def test_transitive_workspace_member_is_in_the_receipt(self):
        media = json.loads(event("staged/crates/media/Cargo.toml", "craft_media"))
        media.update(fresh=True, features=["isobmff", "bitstream"])
        _, staged = artifacts([json.dumps(media), event(self.staged), self.cli], Path(self.staged))
        self.assertEqual(staged["crates/media/Cargo.toml"],
                         [{"target": "craft_media", "features": ["bitstream", "isobmff"]}])

    def test_wrong_missing_or_mixed_encoder_is_not_evidence(self):
        for manifests in ([], [self.stock], [self.staged, self.stock]):
            with self.subTest(manifests=manifests), self.assertRaises(ValueError):
                artifacts([event(p) for p in manifests] + [self.cli], Path(self.staged))

    def test_missing_or_ambiguous_executable_is_rejected(self):
        for binaries in ([], [self.cli, event("cli/Cargo.toml", "effectcraft-cli", "other/cli")]):
            with self.subTest(binaries=binaries), self.assertRaises(ValueError):
                artifacts([event(self.staged)] + binaries, Path(self.staged))


if __name__ == "__main__":
    unittest.main()
