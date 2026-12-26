# Direct conversion of 8-bit movie patches

**Unmeasured.** The CPU exporter already draws and converts just the rectangle returned by damage tracking when the job permits partial rendering. This change removes an intermediate set of planes for that rectangle.

## Why the same samples can be written directly

For ordinary 8-bit 4:2:0, every Y sample depends on one finished RGB pixel. Each U and V sample depends on a 2×2 cell anchored on even canvas coordinates. If all four rectangle boundaries are even, every covered cell has all its inputs in the patch. Moving the output location leaves the inputs, raster summation order and rounding unchanged. The original packing stage still handles alpha and background composition.

The patch is tightly packed. For width P, one pair of RGBA rows occupies 8P bytes. The copied destination picture has a Y stride of W bytes and a chroma stride of ceil(W/2) bytes, where W is the canvas width. Each worker receives two full Y rows and one U and V row each. At horizontal origin X the kernel writes P bytes at X on each Y row and P/2 bytes at X/2 on each chroma row. The old picture remains available to other frames in the batch.

An odd canvas can contain complete cells. When clipping leaves an incomplete cell at the right or bottom edge, the existing patch converter handles it. VP9 mean-colour chroma and 10-bit codes also keep their original conversion. The renderer still decides when damage is trustworthy. This change makes no new inference about equal frames, encoder references or packet reuse.

## Cost and rejection criteria

For an eligible patch of area A, the former three temporary planes held A + A/4 + A/4 bytes. Direct placement avoids allocating those planes and copying their contents into the destination. It still clones the entire previous picture and reads the RGBA patch. Strided writes may have worse locality. The temporary byte count predicts neither peak resident memory nor export time.

The source test `movie_patches_match_full_conversion_across_strides_and_clipped_cells` compares complete patched planes with conversion after replacing pixels in the full RGBA image. It covers a single cell, a block plus tail, odd strides and clipped edges. A byte difference or a missing eligible direct conversion rejects the change.

For a future performance decision, confirm direct conversions and temporary allocation counts in a separate instrumented run. Alternate cold baseline and candidate CPU movie exports for localized motion and whole-frame controls. Keep codec settings, threads and inputs fixed. Compare decoded samples, timestamps, elapsed time and peak resident memory. Require a repeatable benefit without a material regression in controls.
