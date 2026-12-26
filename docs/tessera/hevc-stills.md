# Replaying a stable HEVC P picture

Experimental and off by default. No timing or decode result is available.
Set `EFFECTCRAFT_HEVC_STILLS=1` for the built-in native HEVC encoder with
RGB output and constant QP. The [encoder priors](hint-oracle.md) switch is
independent. The experiment does not need a patched codec. Requesting
hardware or retained output rules it out, including a fallback from a
hardware request. It is outside the combined export switch.

## When a hold pays

This targets a first export that pauses on a title or card *within* a group,
including a short final group. A renderer sharing an immutable packed
picture can supply the same allocation repeatedly. For generated content,
try `EFFECTCRAFT_TESSERA_HOLDS=1` in **both** arms. Repacking into a fresh
allocation can also qualify on Main when the group cache is inactive.

1. A repeated allocation on consecutive lane submissions earns a probe.
   A weak handle keeps the allocation identity unique without retaining
   its pixel buffers. For uncached Main, another route compares every packed
   byte with the previous widened Y, Cb and Cr planes. The scratch must
   belong to the immediately preceding submission. A match avoids writing
   the same words again. This can catch held output from a changing matte
   or expression even when the renderer has no proof of a hold. The encoder
   still encodes the first P picture normally.
2. Compare all filtered Y, Cb and Cr samples before and after that encode.
   The complete coded reference must match. The visible source can differ
   from the reconstruction. A hold may need many attempts or never qualify.
3. If the reference is unchanged, the next use of that same input has the
   same source, reference and QP. The pinned encoder starts new coding
   contexts for each picture. It has only one short-term reference at
   relative picture order −1 and no temporal motion vector prediction.
   At this fixed point the same P slice data produces the same reference.
   Reuse ends on a changed sample, an unverified allocation, a lane gap
   or a key boundary.
4. Each output gets its own timed sample. Update the eight picture order
   bits in the one length-prefixed TRAIL_R unit. The surrounding bits
   make both affected bytes nonzero for every admitted count. No escape
   boundary changes. On motion resuming, the physical encoder still has
   the correct reference. Correct its lagging picture order on each fresh
   P sample until restarting at the scheduled IDR. Unexpected syntax
   before a hit declines reuse. A mismatch after a hit fails the export.

The restriction to the pinned encoder matters. Recheck the prediction
state, slice syntax and counter use on any codec revision. See
[H.265 §§7.4.7 and 8.3](https://www.itu.int/rec/dologin_pub.asp?id=T-REC-H.265-202108-S%21%21PDF-E&lang=e&type=items#page=140).
There is no permission here to repeat arbitrary inter samples or write QP
offsets. Restrict the key interval to 3–256. Decline padding, tiles,
wavefront syntax, reordering, bitrate control and long-term references.

## Cost and controls

On Main and Main10, if the previous filtered reference exactly matches
the input, the probe borrows the input across the synchronous encode and
compares the new reference against it. Otherwise a temporary reference
copy costs three bytes per visible pixel, capped at 32 MiB per lane.
Release it before retaining a sample of at most 1 MiB.
Each allocation needs a memory reservation. When denied, continue ordinary
encoding. Repeated failed probes can cost memory bandwidth. A hit can
avoid widening when no group cache needs the packed picture. During
group capture the full input checks and payload accounting still run.
Complete group hits bypass the lane clock. A late miss rebuilds the prefix
without any still hints. The debug target `effectcraft_export` reports
`HEVC fixed reference replay` for each bypass.

Compare continuous encode and replay on the same build. Require matching
packets, sync flags, composition offsets, reconstructed samples, independent
decode, frame count, audio and seeking at each IDR. Count actual bypasses
and measure wall time, peak memory, and dense regressions separately.

| Regime | Challenge |
| --- | --- |
| Title, cards | Long flat hold, lossy lettering that keeps refining, first IDR and short tail |
| Moving, demo | Resume motion after the hold, change only chroma, switch lanes, miss late in a replayed group |
| Footage, heavy effects | Try fresh allocations, an animated matte under an opaque layer and a one-code shutter change. Measure a late plane mismatch that scans most of the frame before widening. |
| UHD | A 3840 × 2160 Main match reads 12,441,600 source bytes and 24,883,200 widened bytes. An exact filtered reference also avoids a 24,883,200-byte temporary copy. Include parallel lanes and denial under pressure. |
| Main10 | Change just the low bit of the last chroma word. Require a fresh encode |
| Odd or padded | Respect normal output sizing. A cropped reconstruction cannot establish equality of hidden coded samples |
| Alpha and hardware | Use the ordinary path |

A 60-picture hold with one IDR and one stabilizing P could avoid 58 encoder
calls. That count assumes convergence at the first opportunity and a
continuously shared source. Even at equal per-picture cost, a tenfold
encode gain needs the remaining 58 submissions together to cost no more
than four ordinary encodes. Rendering, audio and output remain. No speedup
or broad-corpus quality result is claimed.
