# Arena 9 • Exact holds under opaque covers

## Hypothesis and finding

An animated solid can change its position at every sample while staying
behind a stationary opaque card. At `0b0298e95` the shared CPU batch groups
frames by a key that includes the hidden positions. Damage discovery can
then draw and convert their old and new footprints. The existing
`Certifier` sees both footprints and can prove that the same foreground
pixels cover them throughout a short interval. Reusing that entire picture
would also save the damage walk. Ordinary static holds already share a
picture. Only incremental savings count.

The independent reprojection review found that aligned raster shifts and
processed layer caching already avoid some of the proposed work. Its
moving scene also rotates. The first-export comparison in
`EXPORT-EVIDENCE.md` reported 0.9600× overall and 0.925× on cards, with
different effective encoder settings. Neither study measured this path.
Speed, coverage and memory impact remain unmeasured.

## Scope and falsifier

Use `EFFECTCRAFT_TESSERA_AFFINE=1` for the native shared CPU batch only.
Require a settled, strict, synchronous RGB job at native size and eight
bits per channel. Keep the certifier's bounded solid, transform, colour
and effect rules. Inspect every sample of a contiguous batch of at most
64 frames. Validate IDs, switches and dependencies even on inactive layers.
Only plain solids absent at the reference and every target can be omitted.
Any activity transition or changed Tint amount declines the proof.

If all footprints are fixed, the whole picture holds. Otherwise enlarge
each mover to its own swept box including the old footprint. Apply the
[opaque last-writer calculation](graph.md) in stack order. Every last
writer must be stationary. Adjoining panels can jointly hide motion,
while a one-pixel gap exposing a mover prevents reuse. Even when a moving
box hides another mover, the last writer above both must actually cover
that pixel throughout the interval. Reuse a successful immutable
picture in the same job, or draw the first requested frame in full. Never
shift converted bytes, use an advisory bound, accept a hash as a proof or
skip an encoder submission. Keep only the existing last picture. A miss
returns to ordinary batch processing.

Only a certified whole picture in the same job and packing can seed the
next contiguous batch. Ordinary held keys and patches cannot seed it.
For a movie settled on the CPU, the first draw records its file reads
and each hold carries that record across windows, even if the writer
has consumed the prior window's records. The public tile proof keeps
its detached-job restrictions. With `RUST_LOG=effectcraft_export=debug`, the
`certified CPU hold` message reports the reference, first and last indices
and how many frames shared the picture. A cold singleton shares zero.
Compare with ordinary draws separately to measure incremental savings.

The exact movie and GOP planner (`EFFECTCRAFT_TESSERA_HOLDS=1`) also
uses last writers per sample. For a bottom stack of plain opaque solids
it omits fully hidden positions from the picture key. An independent
title above this stack still contributes its own key. A zero-opacity
layer also loses its position while retaining its activity and opacity.
One exposed frame can now have a separate picture while earlier and
later samples share a representative. All layer dependencies are still
validated. Failing the geometry proof keeps the original position.

An inactive solo layer can still suppress a card. A middle key can uncover
one pixel and return behind the card before the last sample. A foreground
translation can expose its old background. Any of these defeating the
gate falsifies the proof. A large union can also reject good holds, and
paying for both the proof and normal rendering can lose time.

## Kill test for later

**INCORRECT** on one false hold. Compare every sample with independent
uncached whole CPU renders, including the middle excursion, solo, trims,
old-only occlusion, fractional motion, changed Tint, fields, gaps, odd
edges, and concurrent jobs. Compare every plane, decoded frame, colour
tag, timestamp and seek. **BROKEN** on a lost read error, stale reference,
changed stop, progress, flush or publication, or an exceeded memory cap.

**NOT DONE** for compilation, parity and timing. Run five alternating
cold pairs on the same runner through publication, with hidden motion,
ordinary holds and visible motion controls. Count proofs, refused frames
and draws avoided over baseline. Report wall time and peak RSS per scene,
geometric mean and worst regression. **INSUFFICIENT** for promotion if
proof work exceeds 2% of wall, controls regress over 1%, or the target
shows no repeatable net improvement. No general affine warp is enabled.
