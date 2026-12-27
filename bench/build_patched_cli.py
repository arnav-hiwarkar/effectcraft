"""Build a separately identified CLI with the pinned experimental codec patch."""
import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PIN = "a754ce614e68eaa6f767c8ede383085666f89264"
PATCH = ROOT / "patches/craft-libs-all.patch"
DIGEST = "87dacba88e7f07c35005985f0459eb9e84a2dd470bd5890ad49f4f4f7376150c"


STACK = [
    (PATCH, DIGEST),
    (PATCH.parent / "h264-early.patch", "94ecedbed6fcde309b6f36c6a5cf36958cf36992d5c7ccb31c25a3a341584cf2"),
    (PATCH.parent / "av1-partition.patch", "129617c932dfe0ca7cfe1be827fbfa0ef5db6d8bd92d617b245d5c1136cd777a"),
    (PATCH.parent / "hevc-render-hints.patch", "9122e5735d65c87a9da93d12da73877fbcd120065d832e05eaf21b3f1e2c2a46"),
]


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


LINK_PREFIX = b"effectcraft-hevc-stack-v1:"


def mark_encoder(manifest):
    """Bind the experimental HEVC constructor to the actual staged source tree."""
    root = manifest.parent
    source = root / "src/hevc/encode/mod.rs"
    original = source.read_bytes()
    constructor = b"    pub fn new(cfg: EncoderConfig) -> Result<Encoder, Error> {"
    if original.count(constructor) != 1 or LINK_PREFIX in original:
        raise ValueError("cannot uniquely mark the pinned HEVC encoder")
    files = [manifest, *sorted((root / "src").rglob("*.rs"))]
    tree = [(p.relative_to(root).as_posix(), sha(p)) for p in files]
    digest = hashlib.sha256(json.dumps(tree, separators=(",", ":")).encode()).hexdigest()
    # Only in the disposable stack archive. Keep a reference live through
    # thin LTO, once per encoder construction, outside the frame loop.
    marker = LINK_PREFIX + digest.encode()
    statement = b'\n        let _ = core::hint::black_box(b"' + marker + b'");'
    source.write_bytes(original.replace(constructor, constructor + statement))
    return digest


def verify_link(binary, digest=None):
    """A Cargo artifact event alone cannot prove that the CLI linked that code."""
    with binary.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
        start = image.find(LINK_PREFIX)
        if digest is None:
            if start >= 0:
                raise ValueError("stock CLI contains the experimental HEVC marker")
            return
        if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
            raise ValueError("invalid HEVC source digest")
        marker = LINK_PREFIX + digest.encode()
        if start < 0:
            raise ValueError("staged HEVC source hash absent from linked CLI")
        while start >= 0:
            if image[start:start + len(marker)] != marker:
                raise ValueError("wrong or mixed HEVC link markers")
            start = image.find(LINK_PREFIX, start + len(marker))


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root, text=True).strip()


def prepare(source, scratch, root=ROOT, patches=STACK[:1]):
    spec = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["dependencies"]["craft-video"]
    packages = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    locked = [p.get("source") for p in packages if p["name"] == "craft-video"]
    if spec.get("rev") != PIN or locked != [f"git+{spec['git']}?rev={PIN}#{PIN}"]:
        raise ValueError("craft-video manifest or lock pin changed")
    for patch, digest in patches:
        if sha(patch) != digest:
            raise ValueError(f"unrecognized codec patch {patch.name}")
    if source is None:
        home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
        matches = list(home.glob(f"git/checkouts/craft-libs-*/{PIN[:7]}"))
        if len(matches) != 1:
            raise ValueError("supply --source pointing at the cached pinned dependency")
        source = matches[0]
    if git(source, "rev-parse", "HEAD") != PIN:
        raise ValueError("dependency checkout is at a different revision")
    # Only export committed files. Never edit or import a dirty Cargo checkout.
    with subprocess.Popen(["git", "archive", PIN, "Cargo.toml", "crates", "vendor"],
                          cwd=source, stdout=subprocess.PIPE) as archive:
        try:
            subprocess.run(["tar", "-xf", "-"], cwd=scratch, stdin=archive.stdout, check=True)
        finally:
            archive.stdout.close()
        if archive.wait():
            raise ValueError("failed to archive the pinned dependency")
    for patch, _ in patches:
        subprocess.run(["git", "apply", "--no-index", patch], cwd=scratch, check=True,
                       env={**os.environ, "GIT_CEILING_DIRECTORIES": str(scratch.parent)})
    return scratch / "crates/video/Cargo.toml"


def artifacts(lines, expected):
    codecs, binaries = set(), set()
    staged = {}
    scratch = expected.resolve().parents[2]
    for line in lines:
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact":
            continue
        target = message["target"]
        path = Path(message["manifest_path"]).resolve()
        if path.is_relative_to(scratch):
            # Cargo can resolve other members through the staged workspace.
            # Preserve each target and its effective features, including cached builds.
            key = path.relative_to(scratch).as_posix()
            record = {"target": target["name"], "features": sorted(message.get("features", []))}
            entries = staged.setdefault(key, [])
            if record not in entries:
                entries.append(record)
        if target["name"] == "craft_video":
            codecs.add(path)
        if target["name"] == "effectcraft-cli" and "bin" in target["kind"] and message.get("executable"):
            binaries.add(Path(message["executable"]).resolve())
    if codecs != {expected.resolve()} or len(binaries) != 1:
        raise ValueError(f"expected only the staged craft-video and one CLI, got {codecs} and {binaries}")
    return binaries.pop(), staged


def build(manifest, target, root):
    config = "paths = " + json.dumps([str(manifest.parent)], ensure_ascii=False)
    cmd = ["cargo", "--config", config, "build", "--offline", "--locked", "--release",
           "-p", "effectcraft-cli", "--bin", "effectcraft-cli", "--target-dir", str(target),
           "--message-format=json-render-diagnostics"]
    with subprocess.Popen(cmd, cwd=root, stdout=subprocess.PIPE, text=True) as cargo:
        lines = list(cargo.stdout)
        if cargo.wait():
            raise subprocess.CalledProcessError(cargo.returncode, cmd)
    return artifacts(lines, manifest)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, help="local Git checkout of pinned craft-libs")
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--project", type=Path, default=ROOT, help="clean application checkout")
    parser.add_argument("--stack", action="store_true", help="apply all four experimental patches in order")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--prepare-only", action="store_true", help="apply patch without building")
    mode.add_argument("--out", type=Path, help="new directory for CLI and receipt")
    args = parser.parse_args()
    if args.out is not None and args.out.exists():
        parser.error("refusing to replace an existing experiment")
    root = args.project.resolve()
    rev = git(root, "rev-parse", "HEAD")
    patches = STACK if args.stack else STACK[:1]
    with tempfile.TemporaryDirectory(prefix="ec-codec-") as tmp:
        manifest = prepare(args.source, Path(tmp).resolve(), root, patches)
        receipt = {"patches": [{"name": p.name, "sha256": d} for p, d in patches],
                   "head": rev, "codec_rev": PIN, "patch_sha256": DIGEST,
                   "lock_sha256": sha(root / "Cargo.lock"), "compiled": False}
        if "GITHUB_RUN_ID" in os.environ:
            receipt["attempt"] = f"{os.environ['GITHUB_RUN_ID']}.{os.environ['GITHUB_RUN_ATTEMPT']}"
        if args.out:
            if git(root, "status", "--porcelain", "--untracked-files=normal"):
                raise ValueError("build the candidate in a clean checkout")
            target = args.target_dir or root / "target/codec-experiment"
            if args.stack:
                receipt["video_source_sha256"] = mark_encoder(manifest)
            binary, staged = build(manifest, target.resolve(), root)
            if args.stack:
                verify_link(binary, receipt["video_source_sha256"])
            if rev != git(root, "rev-parse", "HEAD") or git(root, "status", "--porcelain"):
                raise ValueError("checkout changed during build")
            args.out.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(dir=args.out.parent) as stage:
                dest = Path(stage) / binary.name
                shutil.copy2(binary, dest)
                receipt.update(compiled=True, compiled_manifest=str(manifest), staged_targets=staged, cli_sha256=sha(dest))
                (Path(stage) / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
                Path(stage).rename(args.out)
        print(json.dumps(receipt))


if __name__ == "__main__":
    main()
