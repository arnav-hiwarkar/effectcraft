# When can a closed group replace fresh pictures?

This is a code argument and a plan for falsification. No builds, tests, decodes,
timings or corpus runs were performed for this change.

## A track has one clock

An MP4 track has one media edit. Suppose its delay and frame duration are both
1001 ticks. A cached tail with one sync sample and zero composition offset
fills a one-picture interval if the reader chooses its own origin. On this
track it actually displays one frame early. That is a counterexample to
using a permutation relative to each group's first sample.

For an independently budgeted group of N pictures, take the frame duration
and delay from the encoder and bind both to the stream key. In decode order
the display slot of sample i is

    i + (composition_offset[i] - track_delay) / frame_duration

Require an exact division, the sync picture at slot zero, and N distinct
slots in [0, N). The input counts used to interleave audio cannot decrease,
precede the sample count, omit the displayed input or exceed N. Ordinary closed groups stay in coded
order, including both streams of an alpha pair. Validate indexed headers
before writing the first sample. Each directly delivered packet must still
match that index. A late failure aborts the staged export.

Sync and timing alone say nothing about bitrate debt. The direct independent
segment path excludes placed histories. The cold dictionary requires the
built-in encoder's repeatable interval, currently 8-bit constant-QP HEVC.
Never use a continuous bitrate export as a source of individual groups.
The separate legacy mixed-history comparison is outside this argument.
Even-budget groups must be compared with a fresh encode under the same
policy. Also report quality and size against the continuous policy.

## Source replacement and overflow

Before direct segment delivery require every source on the opened entry to
have a settled file number and change time no later than job start. A new
cache entry under the same key can be internally consistent and still name
a source replaced since a preceding group was drawn. Weak stamps turn direct
overflow into a miss. A source-free group needs no filesystem identity.
The existing cursor checks the opened entry's source evidence again at
completion and the job retains that evidence until publication.

These checks do not hash footage or make filesystem reads atomic. A buffered
entry on a platform with only size and modification time still has weaker
evidence. The new replacement case records original synthetic packets in an
actual private spool, forces the direct path with a small entry, then replaces
the source with equal-length bytes and restores its mtime, or drops its cache
dependency. A physical spill above 64 MiB still needs exercise on a real disk.

## Cold replay and memory

For period and splice replay, check the disk plan first. Only a single
fresh run covering the whole movie can use the local packet dictionary.
A foreground software HEVC constant-QP export can have an attached GPU
and disk cache if the CPU choice is already settled. Main10 is eligible
only when widening the same byte-rendered input.
Unresolved renderer selection, mixed disk plans and private idle spools
stay on the original schedule. This does not enable splice replay by default.

Finish the disk group before emitting a local hit. Local packets go to
the mux without a disk write or a synthetic source record. Resume fresh
capture at the actual next picture. A later export can still find the
original fresh group by content. If the cache keys differ, the replayed
position may need fresh work on a later export.

A whole-movie disk hit count can conceal missed capture after a splice.
In A A A B A followed by a singleton, A alone could supply four warm
groups. Before a full rerun, export just B and then just the singleton.
Each must come entirely from disk and match the fresh reference at the
new time origin, including sync flags and decode order.

The solid proof compares up to 256 fresh pictures in whole groups. On a
miss after the window fills, overwrite the oldest group and continue
looking through the existing 4096-frame limit. A hit records its source
in absolute fresh order. Replacing a comparison slot cannot retarget a
pending hit or release its packets.

For hit number j, with j starting at zero and group length K, require

    destination = fresh_count + j * K
    source + K <= fresh_count

All offsets are group aligned. Count and validate even the fresh samples
that will never be replayed. Store only referenced sources in increasing
fresh order. The sorted lookup table records each source's last destination.
After that borrow ends, the next mutable access releases the payload and
returns its actual capacity to the same budget. Slots remain stable. The
plan, lookup table, packet descriptors and live payload capacities are
charged. Missing pictures and malformed slices abandon replay at a closed
boundary. If one source exceeds the remaining payload budget or its copy
cannot be allocated, refund its entire prefix and leave its precharged
slots empty. Encode its references fresh. Check those extra pictures for
closed order without advancing the planned fresh offsets. Sound always
advances on the destination clock.

For X A A B B only A and B need storage and their payload lifetimes are
disjoint. In X A A B B A they overlap. If only A fits, make both copies of B
fresh and keep A for its final destination. The decoder case uses original
16×16 planes, a split input batch, groups differing only at an interior
chroma sample, consecutive hits and a one-frame tail. It compares a full
decode and seeks starting at every group to continuous reconstructions.
It also compares the compressed sequence under a budget that forces B
to be made twice with the sequence when both groups fit. This uses the project decoder and does not exercise container edits or audio.

## Where to look for a speedup

Assume 100 equal-cost groups of 24 pictures, one unique intro, 50 copies of
A and 49 copies of B. This is within the frame and solid dictionary limits.
Only three groups need fresh pictures if the proof succeeds and the live
payload fits. The gain over the prior dictionary depends on whether it
would have overflowed. If both approaches fit, expect little change.

Let f be the baseline wall-time fraction that replay cannot remove and o the
extra cost of proof, capture, replay and restarts divided by baseline time.
The idealized time ratio to fresh encoding is f + (1 - f) × 0.03 + o.
At o = 1%, 10× requires f ≤ 6.19%. A 7% fixed share already kills it.
These are assumptions, not observations. Include existing hold and encoder
reuse in the baseline. Unequal groups require cost weighting.

| Corpus | Regime and falsifier |
|---|---|
| Demo, moving graphics | Cold negative controls unless complete groups repeat. Count only muxed hits. |
| Title, cards | Repeated exact poses may fit. A pulse, changed glyph, rotation or unique motion invalidates any affected comparison. |
| Footage, heavy effects | No general cold proof. On warm edits replace a nested source during replay, purge and cancel. Reject stale samples or a changed old destination on failure. |
| 4K | Compare a large unique intro, two disjoint loops, overlapping loops and a single oversized seed. Record peak live bytes, staging traffic and fallback. |
| Alpha, 10-bit, odd dimensions | No expansion of cold codec eligibility. Check paired color and alpha, deep ramps, crop and padding against the same fresh output settings. |

For each scene report cold, unchanged repeat and edited repeat separately,
with identical policy, cores and cache limits. Compare replay disabled,
previous capture and sparse capture. Report wall time, geomean, worst
regression and refusal counts. Independently decode the finished container,
seek across each seam, check sync positions, presentation coverage, fractional
audio timing and tail duration. Reject any artefact, stale source, global
rate splice or missing sample. Reject the performance hypothesis if the
overflow cases gain no end-to-end time.

## Repeated solid mattes and placement blur

With `EFFECTCRAFT_SPLICE_REPLAY=1`, the cold software HEVC dictionary can
also compare plain 2D solid stacks using track mattes, Normal or Screen,
and Preserve Transparency. The existing CPU, source, sample, packet and
output restrictions still apply. The composition may have up to eight
solids. Only Position can animate. Effects, masks, expressions, parenting,
adjustments and 3D remain outside this proof. Image and whole-period
replay retain their original eligibility.

Compare every frame's activation and exact position across the whole
stack, including hidden matte sources and the backdrop. On a candidate
match, compare the adaptive sample count and every finite placement
matrix bit for each moving shutter. The renderer uses the same solid
raster dimensions, travel probes and sample iterator as drawing. This
costs transform evaluations without a source raster or canvas. Stop
discovering hits after 8192 layer-frame comparisons of shutters, keeping
completed proofs. Matching centers with different exposures can exhaust
this budget before a later loop.

Each dictionary slot keeps both the original timeline index for the
shutter and the fresh packet offset for the mux. In A A B A B the first
B starts at timeline group two and fresh group one. The seek test moves
a hidden matte in opposite directions only between frame centers. It
requires both distinct encodes, full forward and cold seek equality,
and a fresh final singleton. Disabling blur makes the movements irrelevant.
Trimming the provider must still change eligibility.

Measure cold wall time, planning time, planned and muxed frames, and peak
memory against ordinary export. Include aligned repeated cards, long
titles with short solid transitions, unique motion, off-grid cuts, and
4K holds. Keep disk hits separate. A high replay count alone cannot
establish an export speedup.

## Constant frame rate over long still spans

Use `EFFECTCRAFT_SPLICE_REPLAY=1` with `EFFECTCRAFT_TESSERA_HOLDS=1` for
this case. Leave variable sample durations off when comparing exports.
The ordinary cold software HEVC writer still emits every picture with
the original duration. Audio advances on that same presentation clock.

For movies beyond 4096 pictures, groups longer than 256 pictures or
stacks deeper than 16 layers, the planner can prove continuous still
spans without classifying each picture. It accepts up to 64 independent
layers of generated solids, fixed shapes, bundled titles and plain
audio-only tracks. This proof requires progressive samples, unit layer
stretch, 8-bpc rendering and native output geometry. It excludes mattes,
shutters, expressions, proxies and adjustment layers. The earlier
shutter comparison has its own limits.

At each fresh group start, find the earliest possible change across
the stack. An inactive layer can enter. An active one can leave or
reach its next layer-relative key. Position, opacity and rotation
may hold before the first key, after the last key or on an outgoing
Hold segment. Linear and Bezier segments decline the proof even when
their endpoints match. A later complete group can reuse this source
only if its last displayed sample precedes that exclusive boundary.
This also rules out a mixed source because its own last sample
already meets or crosses the boundary. A final partial group stays fresh.

Bound discovery to 65,536 complete groups, at most 4096 pictures per
group and 4096 fresh groups examined. Charge the hit list as before.
Consecutive references to the same fresh group share a retirement
record, while every destination still passes the offset checks.

The 6002-picture test expects 93 of 100 full groups to replay across
a one-sample pulse, a returning ramp and a trim. That is a predicted
5580 skipped render and encode inputs, with 422 remaining. The separate
32-layer movie test compares real forward and cold-seek decodes across
an aligned cut and the final singleton. Measure elapsed time and peak
memory with and without splice, keeping renderer, disk state, audio,
rate and GOP length matched. These test expectations are unmeasured.

## Preflight before the first mux batch

Hypothesis. A complete, correctly sealed cache entry can still supply a
bad seam. Checking the entire fixed sync grid and input counts before
selecting a rated history should turn a late mux error or an incorrect
seek point into a fresh encode from frame zero. Timeline-owned exports
should apply the same independent group preflight as ordinary exports
while keeping direct overflow disabled.

Disproof. Seed a five-picture rated movie with a three-picture interval.
Leave the first group valid. Reseal the entry with just the second sync
flag missing, or with only the final alpha sample carrying an incorrect
input count. Reject the change if any prefix replays, any suffix is
borrowed, or the intact history cannot replay in full. For independent
groups, corrupt the first group's interior count. The first group must
go fresh and the short tail must still replay, including on a timeline.
A whole-track permutation alone cannot prove fixed sync spacing.

For AVC, move the sync marker from the last picture to a reordered
reference in display order 0, 3, 1, 2, 4. All display slots still occur
once, but seeking at coded picture one would skip display slots one and
two. Require each sync sample to display at its own coded index under
the common edit. With nonnegative offsets and at most one frame of delay,
later samples can move back at most one slot. Since the sync sample owns
that slot, no later sample can cross the cut. Reject the proof if either
buffered or streamed replay accepts this marker.

These are unrun regressions using synthetic packet metadata. The corpus
and seek comparisons above still apply. No payload parsing, new source
identity scheme or rate policy is proposed. The explicit legacy comparison
mode remains outside the continuous-history guarantee.
