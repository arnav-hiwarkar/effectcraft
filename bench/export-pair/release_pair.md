# v0.27.1 against the fork on your own project

`release_pair.py` runs the shipped CLI of both builds on one real project. It
first exports lossless movies and compares every decoded frame and timestamp.
Then it times whole processes in alternating order for three arms. `base` is
v0.27.1, `fork` is a fresh fork export and `repeat` exports the unchanged
project again from a filled disk cache. Any wrong frame, unreproducible movie,
partial reuse, SSIM loss above 0.0005 or size growth above 1% gives `HOLD` and
no ratios. A ratio above 1 favours the fork.

## Mac setup, once

Needs Xcode command line tools, stable Rust, Python 3.11 or newer and FFmpeg.
The release commit is in the fork's history, so no other repository is used.

```sh
git clone --branch 10wh/all https://github.com/arnav-hiwarkar/effectcraft.git ~/ec-fork
cd ~/ec-fork
git worktree add --detach ~/ec-base 2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd
(cd ~/ec-base && cargo build --locked --release -p effectcraft-cli)
cargo build --locked --release -p effectcraft-cli
```

If this file is not on `10wh/all` yet, run
`git checkout factory/final-proof` in `~/ec-fork` before building.

## Runs

Plug in power and quit other apps. Each output directory must be new. Lossless
1080p needs about 6 MB per frame per build, so trim long projects with
`--start` and `--end` in seconds.

```sh
cd ~/ec-fork
P="$HOME/path/to/project.ecproj"
B=~/ec-base/target/release/effectcraft-cli
F=~/ec-fork/target/release/effectcraft-cli
pair() { python3 -B bench/export-pair/release_pair.py "$P" "$@"; }

# 1. CPU and software H.264 on both sides, then unchanged repeats
pair ~/ec-cpu --base "$B" --fork "$F"
# 2. GPU compositing on both sides
pair ~/ec-gpu --base "$B" --fork "$F" --gpu
# 3. VideoToolbox in the fork against software H.264 in v0.27.1
cargo build --release --bins --manifest-path helpers/videotoolbox/Cargo.toml --target-dir ~/ec-vt
V=~/ec-vt/release/effectcraft-helper-videotoolbox
pair ~/ec-hw --base "$B" --fork "$F" --gpu --fork-encoder hardware --video-helper "vt-probe=$V"
# 4. One opt-in switch, fork against itself
pair ~/ec-flag --base "$F" --fork "$F" --fork-env EFFECTCRAFT_EARLY_MATTE=1
```

Run 3 has no repeat arm. Hardware encoders need not write the same bytes
twice, so the worst SSIM and size of all its movies decide the verdict.

Send back `manifest.json`, `jobs.jsonl` and `result.json` from each directory.
Every inherited `EFFECTCRAFT_*` variable is removed, so the fork arm uses its
shipped defaults plus only the switches named by `--fork-env`.

## Limits

Audio is off. The OS file cache is warm after the lossless pass, so this is not
a cold-disk result. SSIM compares both delivery movies with the v0.27.1
lossless movie in 8-bit 4:2:0. Use at least five pairs and several projects
before quoting a number. One project never supports a general claim.
