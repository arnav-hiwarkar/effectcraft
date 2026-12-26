"""Build the offline AV1 screen from the workspace pin without enabling rav1e for exports."""

import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib


def build(output):
    root = Path(__file__).resolve().parents[1]
    video = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["dependencies"]["craft-video"]
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        shutil.copy(root / "Cargo.lock", work)
        (work / "Cargo.toml").write_text(f"""
[package]
name = "rav1e-recheck"
version = "0.0.0"
edition = "2024"
publish = false

[[bin]]
name = "rav1e-recheck"
path = {json.dumps(str(root / 'bench/rav1e.rs'))}

[dependencies.craft-video]
git = {json.dumps(video['git'])}
rev = {json.dumps(video['rev'])}
features = ["av1", "av1-large-encode", "threads"]
""")
        target = work / "target"
        for action in ("test", "build"):
            subprocess.run(["cargo", action, "--release", "-j1", "--target-dir", target], cwd=work, check=True)
        shutil.copy(target / "release/rav1e-recheck", output)


if __name__ == "__main__":
    build(sys.argv[1])
