# Arena 3 · Delay the sparse 4:2:0 picture copy

## Hypothesis and finding

At `0b0298e95`, a stationary patch can change packed bytes without changing
any Y, U or V sample. Alpha is ignored after packing, and quantization can
erase RGB changes. On a large canvas the saved picture copy may outweigh
the cost of comparing converted tiles. Speed and hit rate are unmeasured.

The batch keeps earlier outputs in its result vector and the patcher borrows
an Arc. Unique ownership is unavailable for adjacent partial draws here.
The existing sparse planner verifies packed rows and caps work but clones
the entire previous picture before converting even the first dirty tile.
Already identical patches and known holds have no additional copy to save.

Use `EFFECTCRAFT_PRIOR_PROBE=sparse` on CPU movie partial draws. Preserve the
existing consecutive index, weak picture identity, converter, extent, plane
length and complete 2×2 cell requirements. The verified edges and clean tiles
stay at the same canvas positions. Convert each remaining tile once. Compare
its Y and both chroma planes against the same immutable picture using canvas
strides, including rounded-up chroma stride on odd canvases. On first
difference clone once, apply that conversion and write the remaining tiles.
Only a complete match returns the same Arc. Retain the new packed bytes for
the next comparison even when sharing the output.

With `RUST_LOG=effectcraft_export=debug`, `prior420 result=equal_planes`
identifies a copy avoided after sparse conversion. Those dirty pixels still
count toward `converted_px`. Plain edge matches do not count as these hits.

Preserve the 8 MiB packed history limit, 32 dirty tiles, quarter-band limit
and ordinary dense fallback. No extra picture history. A changed first tile
pays comparison overhead. A late difference can waste nearly all comparisons.
Only byte-derived Eight, EightMean and Ten participate. No native deep or
GPU claim. No change to drawing, fields, job control, submission, flush or
publication. Equal input planes never authorize a codec skip.

## Falsifiers and gates for later measurement

* Start with two dirty corners. Change only ignored alpha in the first and
  only chroma in the last. Also try a one-code ten-bit difference, even
  clipped tiles on odd canvases, unaligned edges, translations, stale
  pictures, gaps, holds, dense noise and edits after a shared output.
  Compare every word to ordinary patching and full conversion. Preserve
  earlier pictures. Reject any drift in planes, packets, independent decode,
  seeks, timing, colour, audio, cancellation, progress or output replacement.
* Count actual sparse conversions and avoided copies separately from holds.
  Compare this mode to base sparse and disabled using at least five alternating
  cold pairs per scene on one host, identical settings, logging off, through
  final publication. Kill below 1.5× whole-export speed on still or sparse
  targets, above 1% slowdown on dense controls, or on any memory budget breach.
  Report per-scene medians and peak RSS. A microbenchmark alone cannot pass.

**INCORRECT** to infer encoder state from input equality, as the independent
ROI review illustrates. **INSUFFICIENT** evidence of useful coverage. The
older moving16 profile put conversion at 0.7–3.4% of wall time and did not
isolate picture copies. The revision drift in `EXPORT-EVIDENCE.md` concerns
different heads. **NOT DONE** compilation, parity, fault, memory and speed
measurements. Keep the experiment off by default.
