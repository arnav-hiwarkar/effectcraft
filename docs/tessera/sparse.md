# Sparse conversion inside a previous patch

## Hypothesis

At `cf5ad2510`, two small edits near opposite corners of a stationary damage
rectangle can defeat both edge scans. Most of the middle can still be byte
identical. Comparing 64×16 tiles there could cost less than converting the
entire band. For example, two dirty tiles in a 1024×512 band leave 510 of
512 tiles reusable. This saves conversion only. Drawing, packing RGBA,
copying the picture once on a partial hit and submitting every picture remain.

The historical moving16 profile (run 51940114383) reported 72% equal area
in 64×64 tiles but only 0.7–3.4% of wall time in interframe conversion.
Even removing 3.4% entirely gives about 1.035× in a serial model. That
profile did not measure this path. Known holds already share pictures and
the current Eight path already writes directly into the destination. There
is no measured speed or parity result for this experiment.

## Counterexamples and limits

A moving rectangle can have identical local bytes and different destination
pixels. Only the existing edge path may copy translated rows from immutable
planes. Interior reuse requires identical canvas coordinates, the exact
preceding output and converter, consecutive indices, equal dimensions and
complete aligned 2×2 cells. Compare final packed bytes, including alpha.
Equal luma can hide a chroma change. A single blue change in the last pixel
of an unsampled second row must invalidate that tile. Sampling can only
choose ordinary conversion. No sample or hash authorizes a skip.

Use `EFFECTCRAFT_PRIOR_PROBE=sparse` for this experiment. The value `1`
retains the original edge probe. Default export keeps no probe history.
After edge trimming, consider 16–4096 tiles and sample up to 64 bytes from
each of 16 first rows. Abort before copying any planes on four sample
misses, more than 32 dirty tiles or more than one quarter dirty area in the
remaining band. Fall back to the existing
single middle-band patch. Retain at most the existing 8 MiB packed allocation
per batch. Keep at most 32 dirty rectangles and one tile of packed scratch.
Noise, one edit in every tile, thin slivers and repeated small conversion
calls can erase any gain. Even a rejected scan costs reads.

## Conversion and accounting

An accepted scan partitions the entire band. Each tile either matches in
every row or goes on the conversion list. Even origins, even tile steps and
even band ends keep clipped tails on cell boundaries. Pack a dirty tile
into at most 4096 bytes. Eight writes row pairs directly into the one
picture copy. EightMean and Ten use the picture's converter and place one
temporary tile of planes at a time. Chroma uses the canvas width rounded
up after halving. No partial conversion precedes a dense fallback.

With `RUST_LOG=effectcraft_export=debug`, `prior420` reports `tile_px` as
the extra in-place reuse within the band. It is included in `still_px`.
Only `still_px + translated_px + converted_px` sums to the patch area.
Zero incremental reuse can mean ineligibility, a dense rejection or a
complete edge hit. Compare against the same frame sequence with `1`.

## Kill criteria

Before adoption compare default export, edge-only, sparse and fresh whole
conversion. Require observed incremental reuse with corner edits and a thin
vertical mover. Include the last byte of either row, clipped even tiles on
odd canvases, odd damage edges, overlapping translations, near-dense inputs,
discontinuities, held runs, replaced pictures, converter changes and all
three code modes. Reject any changed plane, outside write, mutation of an
earlier picture, packet, independently decoded sample or timing difference.
Reject extra picture copies, unbounded retention or a fallback that loses
direct placement. Alternate at least five paired cold exports on one host
with logging off through flush. Reject absent repeatable wall gains over both
controls on target cases, any control regression over 1% on dense motion,
noise, footage or whole draws, or a peak memory budget violation. These
gates remain open.
