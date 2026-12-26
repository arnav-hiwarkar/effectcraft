# 10wh/all — what is in here (promoted 2026-12-26 ~16:55 IST)

Arnav caught `10wh/all` stale at 05:05Z. Work had continued on side branches
and in a local craft-libs checkout; it just was not promoted. This commit
fixes the visibility, and lanes now push + promote regularly.

## In this branch (effectcraft code)
- Everything up to 69e226fa9 (05:05Z): byte canvas, grade, tiles/parts/skip,
  flat-area grading, render-log lock fix.
- PROMOTED NOW: `10wh/gpu-path` 787d23976 (10:41Z, fast-forward) — packed
  4:2:0 planes from the GPU for HEVC/AV1/VP9 too (was H.264 only), CPU frames
  converted on render threads, 1.5/3 B/px held instead of 4 B/px RGBA.
  Unit suites green on fork CI (51936194056, all 7 jobs incl. full gpu
  suite; kernel = CPU conversion, 0 codes differ, 8/10-bit, odd sizes).

## Encoder work (craft-libs, as a patch — not yet a craft-libs PR)
`patches/craft-libs-all.patch` = cumulative craft-libs `all-fast`
(b0e26111b3) against pinned rev a754ce614e. Apply to a craft-libs checkout
at that rev; bench/unit branches on this fork do exactly that in CI.
Contains, all measured on whole exports unless noted:
- H.264 exact early exits: 1.3–1.8x encoder, byte-identical.
- HEVC wavefront coding: 1.52–2.01x vs previous best, 3.5–6.2x vs original,
  size -0.4..+2.1%, PSNR ~same (bytes change — Arnav approved slightly
  different correct outputs 2026-12-26).
- HEVC decision shortcuts: another 1.28–1.41x over wavefront on whole
  exports, size -2.3..+0.14% (51933501355).
- AV1 wavefront + split-limit (exact, same bytes): lab 1.17–1.38x, whole
  exports demo 1.04x / moving+cards 1.02x (51936134018) — exact, never slower.
- VP9 parallel: 2.3–3.9x byte-identical. ProRes parallel: 4.5x whole export.

## Not promoted yet (in flight, own branches, pushed)
- `10wh/flow-bytes` 115001081 (11:17Z): movie layers from decoded bytes,
  10/12-bit straight to 8-bit levels. CI running (51940031432), not compiled
  locally yet — promote when green + measured.
- `10wh/hw-encode` (11:17Z): hardware H.264/HEVC export hook + helper client
  + stand-in tests. WIP, tests not run yet.
- `10wh/dirty`, `10wh/convert`, `10wh/draw`/`10wh/shadow`, `10wh/stack`,
  `10wh/tails`: convert-only-changed / drawing lanes, started ~11:07Z.
- Rejected/parked honestly: AVX2 runtime dispatch (0–4%), tile sampling
  (2–4%), touch fix (0–2%).

## Headline totals (byte-identical unless noted, 4-core CI)
Best first export 5.92x (6.85x cards4k PNG + mimalloc), demo 1.50–1.55x,
peak memory 3876 -> 1121 MB. HEVC with wavefront+shortcuts is the biggest
single-format win. No universal 10x on CPU/4 cores; GPU + media engine are
the remaining levers and are now active lanes.
