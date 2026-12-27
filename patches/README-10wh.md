# Baseline encoder patch and historical measurements

See [the development snapshot](../SYSTEM-AND-PROOF.md) for current scope. This file records the earlier baseline.

## Compare stock and patched encoders

A normal CLI build uses the stock locked dependency. Run the following in a clean
checkout with Python 3.11+, Git, tar and a populated Cargo cache. Set OUT to a
new directory outside the checkout. Build both CLIs from the same revision.

```sh
cargo build --release --locked -p effectcraft-cli
python3 bench/build_patched_cli.py --prepare-only
python3 bench/build_patched_cli.py --out "$OUT"
```

Preparation checks the manifest, lockfile, local dependency commit and patch digest.
It archives the pinned tree into temporary storage and applies only the base patch.
Pass `--source PATH` to disambiguate multiple cached checkouts. Preparation alone
generates no executable. The build uses an offline Cargo path override and a
separate target directory. It rejects missing, stock or mixed video manifests
in Cargo's artifact stream. Keep `receipt.json` with the resulting executable.
Its absolute manifest path is diagnostic and disappears after the build.
Check `staged_targets` for every local sibling Cargo built and its features.
The path override can bring in the pinned, unmodified `craft-media` through
the workspace and Cargo can warn about path dependency differences. Compare
compiled features with stock before attributing a timing change to the encoder.
The source archive is pinned even when Cargo resolves a sibling locally.

Compare the output against the stock CLI on the same runner with identical
settings and independent cold caches. Record application changes versus a prior
stock build separately. A change in coded bytes requires decoded quality, size,
timing and seek checks before any performance result can be accepted.

## Four-build experiment

For a separate manual run, select `compare_stack` alone on the fork's export
regression workflow. Use two clean, distinct revisions with the same locked
encoder pin. The 0.27.1 reference is `2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd`.
A baseline needing source repairs is ineligible. Both runners receive one
identical set of patches from the candidate, in order from the base patch
through H.264 early exits, AV1 partition search, HEVC render hints and HEVC
mode decisions. The experiment measures the compiled changes. It cannot prove that a project
exercised an optional hint or fast path.

The stock base/head comparison runs first. On the same measurement runner
the two `*-codec` reports isolate the stack at each revision, `application`
holds the stack fixed, and `combined` measures stock base against patched
head directly. Each comparison starts fresh processes for five alternating
pairs per scene. Do not multiply speed ratios. All comparisons retain the
full correctness and regression screen. The run fails on any hold or error.

To verify patch application alone use
`python3 bench/build_patched_cli.py --stack --prepare-only`. No Cargo build
runs in that mode.

## In this branch (effectcraft code)
- Everything up to 69e226fa9 (05:05Z): byte canvas, grade, tiles/parts/skip,
  flat-area grading, render-log lock fix.
- PROMOTED NOW: `10wh/gpu-path` 787d23976 (10:41Z, fast-forward) — packed
  4:2:0 planes from the GPU for HEVC/AV1/VP9 too (was H.264 only), CPU frames
  converted on render threads, 1.5/3 B/px held instead of 4 B/px RGBA.
  Unit suites green on fork CI (51936194056, all 7 jobs incl. full gpu
  suite; kernel = CPU conversion, 0 codes differ, 8/10-bit, odd sizes).

## Encoder work (craft-libs, as a patch — not yet a craft-libs PR)
The checked-in patch targets `a754ce614e68eaa6f767c8ede383085666f89264`.
Its SHA-256 is `87dacba88e7f07c35005985f0459eb9e84a2dd470bd5890ad49f4f4f7376150c`.
It contains the HEVC wavefront implementation. Its HEVC frame decisions,
encoder and integration tests match `4ea6a460f0`. The complete later
`b0e26111b3` patch differs in those three files. Use a separate checkout of
the pinned dependency if evaluating the patch and record the resolved
`craft-video` source.

Historical results for individual changes follow. They were collected
on other revisions and do not establish the performance of this snapshot.

- H.264 exact early exits: 1.3–1.8x encoder, byte-identical.
- HEVC wavefront coding: 1.52–2.01x vs previous best, 3.5–6.2x vs original,
  size -0.4..+2.1%, PSNR ~same (bytes change — Arnav approved slightly
  different correct outputs 2026-12-26).
- Separate experiment outside this patch. HEVC decision shortcuts gave another 1.28–1.41x over wavefront on whole
  exports, size -2.3..+0.14% (51933501355).
- AV1 wavefront + split-limit (exact, same bytes): lab 1.17–1.38x, whole
  exports demo 1.04x / moving+cards 1.02x (51936134018) — exact, never slower.
- VP9 parallel: 2.3–3.9x byte-identical. ProRes parallel: 4.5x whole export.
