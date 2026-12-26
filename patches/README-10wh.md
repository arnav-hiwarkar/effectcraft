# Baseline encoder patch and historical measurements

See [the development snapshot](../SYSTEM-AND-PROOF.md) for current scope. This file records the earlier baseline.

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
