# AV1 replay of static pictures and moving loops

**Unmeasured, opt-in.** Set `EFFECTCRAFT_AV1_GROUP_REPLAY=1` for an
export. The separate AV1 hold policy takes precedence if enabled.
Leave replay disabled when comparing the stock path. Native built-in constant-quality AV1 in MP4 and WebM can
reuse a group when each input matches its counterpart in a prior group.
A cursor can move inside a group and repeat its path in the next. This works on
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

## One picture and reversible edits

For static content, the encoder retains one input and its compressed
packets. For a sparse animation it also saves the previous samples of
each changed 32-sample block and the boundary between transitions.
Exchanging the saved samples with the live picture reverses the change.
The saved block then contains the forward edit. Applying the edits
backward in reverse order restores the key picture even when several
edits touched the same block. Applying them forward visits the inputs
in display order. Rewinding uses no second full picture.

Each replay compares the expected picture with all three final planes,
including short final chroma blocks. A weak handle to the same immutable
allocation proves equality only if the expected picture has stayed put.
A held input across a scheduled change must still be compared. Sampling
luma can disqualify dense motion early. It cannot authorize reuse.

On a mismatch after a replayed prefix, rewind to the key and rebuild
the prefix from its original pictures before encoding the edit. Every
rebuilt packet must match the emitted packet or the export fails. Stop
requests interrupt this work between pictures. A full storage budget
during collection discards the candidate before any of it is replayed.

Each worker has a separate cache. An interval of 1 through 120 and more
than one group are required. A partial second group can use a prefix.
Workers assigned just one group on the round-robin schedule skip cache
allocation. Dynamic scheduling may then miss an opportunity.

The cache reserves 1 MiB of compressed payload plus packet slots and one
complete 10-bit input when needed. Eight-bit jobs use the existing widened
scratch. Changes require a separate reservation of at most 4 MiB per
worker within the remaining budget. Dense or oversized changes fall back
to ordinary encoding. Bitrate mode, external helpers, secondary ladder
encoders and the optional show-existing path stay separate.

## How to disprove a win

Compare the same render at `83ca54e58` (static cache only) and the candidate with identical
settings, worker count and cold retained storage. Leave AV1 holds off.
Require identical elementary packet bytes, key positions and timestamps,
then seek from each group and compare decoded frames. Use a one-frame
chroma edit near a group boundary to force reconstruction. Inspect
`effectcraft_export` debug logs for each worker's `AV1 group lane`
line. The `moving_group_hits` count includes holds inside a moving group.
Only count successful exports. The number of encodes avoided is
replays less reconstructed pictures. A lane with no hits emits no line.

Try static titles, looping cards, a frozen footage frame, an alpha-only
matte, 4K and odd dimensions at both depths. On a moving graphic compare
a key interval matching the loop with one a frame longer. Hold the cursor
still on a frame where it should move and verify the prefix repair.
Include demo, camera footage and heavy effects as controls. Compare peak
memory and longest frame delay as well as wall time. A short run split
across many workers may give each worker only one group. Late edits
can move a large amount of work onto one frame. For twenty identical
groups per worker, the ideal encoder call reduction is 95%. To reach
10× overall in that case, the removed work must originally account for
at least 90% of export time, after charging replay and reconstruction.
