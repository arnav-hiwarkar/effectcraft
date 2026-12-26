# Exact reuse of movie input rows

Experimental and unmeasured. Set `EFFECTCRAFT_PRIOR_PROBE=1` to enable it. Use `RUST_LOG=effectcraft_export=debug` for diagnostic runs. Leave logging off for timings.

## What changes

Two consecutive partial CPU draws often contain some of the same pixels. The difference between the origins of their damage rectangles suggests where to look. It does not prove that any layer moved. The probe compares all four final RGBA bytes per pixel along matching leading and trailing pairs of rows. Both rectangles must have the same extent, even dimensions and even origins. Each reused 2×2 cell therefore has exactly the same input samples in the same order for the job's fixed converter, including both chroma components.

An exact match at the same position leaves the corresponding input rows in place. A complete stationary match shares the existing picture. For a translation, each verified band is copied from the immutable previous Y, U and V planes into a separate output picture, including when the rectangles overlap. The middle band uses the standard converter once. If the probe finds no verified band, the entire patch goes through the usual conversion. The codec still receives every picture on the original schedule.

Only the serial movie path that draws parts and packs them to 4:2:0 can benefit. This includes 8-bpc renders destined for 10-bit planes and the mean-colour VP9 converter. Existing renderer-known holds already share a picture. Parallel GOP renders, whole draws, deep project renders, GPU plane readbacks, RGBA and separate alpha tracks do not participate. A whole draw or a new batch clears the evidence. One existing RGBA allocation of up to 8 MiB capacity can live until the next draw or batch end. Peak memory could increase. A batch of one cannot produce a hit.

## Reading the evidence

Each eligible patch logs a `prior420` line. The sum of `still_px`, `translated_px` and `converted_px` covers the damage rectangle only. Translation counts equivalent samples, including flat backgrounds. It does not measure physical motion. `retained` reports whether the source can seed the next comparison. A cold history, incompatible extent or chroma alignment, invalid comparison layout or unequal edge pairs yield a full conversion. No lines means no evidence of use. These counters measure work selected before encoding and say nothing about codec decisions or saved seconds.

## Decision rule

Earlier lab work illustrates the limits. In run 51944487446 the HEVC heuristic reached 1.171× encoder geometric mean at 20 Mbps but slowed moving by 1.90%. The H.264 control in 51947361515 paid for mask construction. In 51946637326 the VP9 and AV1 experiments missed luma or size limits in 17 of the first 36 settings. None measures this change. Even the largest RGB-to-YUV share in the earlier moving16 profile was 3.4%, in a different render regime.

Before adoption, require identical input planes, packets, decoded frames and timestamps against the unmodified path. Exercise overlapping translations in both directions, chroma-only changes, a one-row change in either half of a pair, odd edges, cuts, held frames, batch boundaries, disabled paths and constrained memory. Require observed stationary and translated hits. Alternate at least five paired cold exports on the same host. Reject on any output difference, no wall-time reduction for either intended case, more than 1% slowdown on a control, or a memory budget violation. Measure complete exports through flush and publication.
