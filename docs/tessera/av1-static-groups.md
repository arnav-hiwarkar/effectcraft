# AV1 replay of static keyframe groups

**Unmeasured.** Native built-in constant-quality AV1 in MP4 and WebM can
reuse a complete group when the next inputs are identical. This works on
the final 4:2:0 planes regardless of how the renderer produced them. It
does not discard timestamps or render work. Ordinary audio, muxing and
publication still run.

## Why an encoder may skip a group

In the pinned encoder at `a754ce6`, the picture counter in constant-quality
mode selects keys modulo the interval. A key starts without the preceding
reconstruction, motion vectors or entropy context. There is no bitrate
history. Skipping exactly one interval leaves the next key independent.
Revisit these assumptions on a codec update. Inter pictures within one
group can differ despite identical inputs, so the cache retains a separate
packet for every position. A stored group must start with a shown key
and sequence header and continue with shown inter pictures. The original
key flags and packet bytes go to the mux at the current clock.

An encoder collects only a group with one constant input. It compares
every plane, including the final chroma cells on odd sizes. A weak handle
to the same live immutable allocation can prove equality without scanning.
On an edit after a borrowed prefix, the encoder rebuilds that prefix from
the saved input before encoding the edit. Every rebuilt packet must agree
with the corresponding emitted packet or the export fails. Stop requests
interrupt this work between pictures.

Each worker has a separate cache. At least two groups in the movie and
an interval of 1 through 120 are required. The cache reserves up to 1 MiB
of compressed payload plus packet slots and one complete 10-bit input
when needed. Eight-bit jobs reuse the existing widened scratch. Rejected
storage, an oversized group or varying input leaves normal encoding
available. Bitrate mode, external helpers, secondary ladder encoders and
the optional show-existing path stay separate.

## How to disprove a win

Compare the same render at `f120f596c` and the candidate with identical
settings, worker count and cold retained storage. Leave AV1 holds off.
Require identical elementary packet bytes, key positions and timestamps,
then seek from each group and compare decoded frames. Use a one-frame
chroma edit near a group boundary to force reconstruction. Inspect
`effectcraft_export` debug logs for each worker's `AV1 static group lane`
line. Only count successful exports. The number of encodes avoided is
replays less reconstructed pictures. A lane with no hits emits no line.

Try static titles, cards, a frozen footage frame, an alpha-only matte,
4K and odd dimensions at both depths. Include demo, moving graphics,
camera footage and heavy effects as negative controls. Compare peak
memory and longest frame delay as well as wall time. A short run split
across many workers may give each worker only one group. Late edits
can move a large amount of work onto one frame. For twenty identical
groups per worker, the ideal encoder call reduction is 95%. To reach
10× overall in that case, the removed work must originally account for
at least 90% of export time, after charging replay and reconstruction.
