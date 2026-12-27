# HEVC encoder builds compared on the same pictures

`hevc_encoder_ab.py` answers one question: does a change to the software HEVC
encoder save processor time without spending bits or quality? It encodes the
same raw 4:2:0 pictures with two or more builds at four quantisers.

It times encoder calls only. Rendering, conversion, muxing and start-up are
outside, so **no ratio here is an export speedup**. Whole exports belong to
[`export-pair`](export-pair/README.md) and `hevc_matrix.py`.

A default EffectCraft build has the stock encoder of the pinned craft-libs
revision, the same source as 0.27.1. The other builds exist only through
[`build_patched_cli.py`](build_patched_cli.py). Name the build with every number.

## Build

Copy `hevc_encoder_ab.rs` into `crates/video/examples/` of each craft-libs tree.
**Give each tree its own `CARGO_TARGET_DIR`.** In a shared one Cargo takes the
library of the first tree for all of them, and every arm is the same encoder.
The workspace's ordinary `dev` profile already compiles `craft-video` at
opt-level 3 and keeps its debug assertions, which check that the decision and
the arithmetic coder end every block in the same state. Both sides pay for them.

```sh
cargo build -j1 --offline -p craft-video --no-default-features \
    --features hevc-encode,threads --example hevc_encoder_ab
```

## Run

Clips are `NAME-WxH.yuv` (bytes) or `NAME-WxH.p10` (little-endian 10-bit words).

```sh
python3 bench/hevc_encoder_ab.py out.jsonl --arm stock=./stock --arm new=./new \
    --clips clips/*.yuv clips/*.p10 --frames 12 --repeat 3
```

Needs FFmpeg, NumPy and SciPy. An interrupted run continues in the same file, and
refuses results of other builds. Without `--clips` it only reports `out.jsonl`.

- Arms alternate in order from repeat to repeat. Speed is the median of paired
  processor time, geometric mean over quantisers, then over clips. `worst` is the
  slowest single clip and quantiser. On a shared machine trust `cpu`, not `wall`.
- The first repeat of every cell is decoded by FFmpeg and must equal the
  encoder's reconstruction. PSNR is taken from the decoded pictures.
- BD-rate is the mean size change at equal PSNR over the shared range, per plane.
  A curve that is not monotonic or has a plane without error gives `n/a`, never
  a guess, and the last line says how many clips each mean covers.
- An encoder whose output differs between repeats is refused.

Processor time counts work, not latency. It says nothing about how well rows
share the cores of a larger machine.
