# Replaying a stable HEVC P picture

Native built-in HEVC exports with RGB output and constant QP now try a
guarded form automatically on the stock encoder. No timing or decode result
is available for this change. Set `EFFECTCRAFT_HEVC_STILLS=0` to disable it.
An unset switch requires the input to match the full filtered reference
before and after encoding and **two consecutive ordinary P pictures** to
match byte for byte except for their validated picture-order fields. Only
the next matching input can bypass encoding. There is no reference snapshot
in this mode. An independent lane can establish equality from all three
planes even when its picture allocation changes.

`EFFECTCRAFT_HEVC_STILLS=1` explicitly selects the broader experiment below.
It permits a snapshot and a single stabilizing P picture. Both modes run
only on fresh software submissions, including fresh groups in retained jobs
and a software fallback after a hardware request. Hardware samples and
packets served by the disk cache bypass this constructor. The
[encoder priors](hint-oracle.md) switch remains independent.

## When a hold pays

This targets a first export that pauses on a title or card *within* a group,
including a short final group. A renderer sharing an immutable packed
picture can supply the same allocation repeatedly. For generated content,
try `EFFECTCRAFT_TESSERA_HOLDS=1` in **both** arms. For uncached 8-bit Main,
a fresh allocation can also qualify when all three packed planes match the
previous submission's widened input exactly.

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
   Reuse ends when input equality cannot be proven, at a lane gap or at a key boundary.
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
group capture, a verified owner can also borrow the retained full planes.
Each sample still counts toward the payload budget.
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

An automatic 60-picture hold with one IDR and two confirmed P pictures
could avoid 57 encoder calls. The explicit experiment could avoid 58.
Both counts assume convergence at the first opportunity. Even at equal
per-picture cost, a tenfold automatic encode gain needs the 57 bypasses
together to cost no more than three ordinary encodes. Rendering, audio and output remain. No speedup
or broad-corpus quality result is claimed.

## Immutable inputs in the built-in HEVC group cache

The serial constant-QP group cache works independently of the experimental
still switch. Cache slots can record a weak handle to the packed picture
after a successful encode or full comparison. Such a handle keeps an
allocation identity unique while releasing the owner's sample storage
when the last strong reference disappears. A changed allocation, including
copy-on-write, requires ordinary input checks. The existing retained full
pictures and lossless patches remain subject to the same cache limit.

During group fill, a matching owner can supply an already widened full
picture. A patch's base alone cannot supply that picture. During replay,
a matching owner can bypass widening and all three plane comparisons. A
fresh owner verified in any slot can also qualify if both slots
share the very same base and the same patch, or both share the base with
no patch. Each hit emits the requested slot's own timed sample. The
ordinary encoder handles partial tails and the cache remains disabled for
single-group lanes.

Alternating graphics can recur within one group. When retaining a full
picture at each position would exceed the payload budget, capture also
looks for earlier matching pictures beyond the immediately preceding
one. With a new owner, three samples per plane and the first changed
block of each patched plane can rule candidates out. At most two older
candidates get a full comparison, including every unchanged span. A miss
takes the usual patch, full storage or cache refusal path. Sharing saves
only input storage. Every position retains and pays for its own packet.

For example, five distinct buffers holding 3840 × 2160 4:2:0 words take
124,416,000 bytes before packets, above the 96 MiB cache ceiling. Two
retained pictures for an alternating A–B sequence take 49,766,400 bytes
plus packets. This is a storage calculation. For a tenfold encoder-stage
gain over twelve equal-cost groups, first capture and all eleven verified
replays together must cost at most 1.2 ordinary groups. Include fresh
allocations and a moving subject on a common background in the trial.

On divergence the encoder still processes the entire matching prefix.
The first sparse submission seeds one scratch picture from the group
base. For the next sparse input with the same base, restore the previous
patch's changed blocks from that base, then apply the next patch. Identical
patches can reuse scratch unchanged. Full pictures pass straight through
without overwriting scratch. Discard scratch when repair ends.

For a replay trial, compare warm repeated groups to renewed allocations
and to a continuous encode. Include one late chroma change, alternating
sparse patches on a common base and a final partial group. Report time in
cache lookups and in prefix reconstruction separately from encode and
total export. The opportunity is largest on held 4K graphics. A short
movie, fresh pictures throughout or a single-group lane can see little
benefit. Neither speed nor packet equivalence has been measured here.
