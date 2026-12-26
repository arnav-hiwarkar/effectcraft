# Repeating closed groups in a first export

The [later hold experiment](astra20-hold-elision.md) extends the original scope below.

The renderer can recognize A B A without drawing A twice. Encoding every
picture still spends work on identical closed groups. The hypothesis is
that a repeated animated card can pay once for its initial full group and
pay only comparison, audio and mux costs for each matching group. With
N full identical groups and no tail, all but 1/N of the pictures can avoid
encoding. That is an operation count. Job time and quality are unmeasured.

The existing solid dictionary retains its own restrictions. On a miss in
eligibility, try a second rule when both EFFECTCRAFT_SPLICE_REPLAY=1 and
EFFECTCRAFT_TESSERA_HOLDS=1 are set. Use only constant-QP, immediate,
closed HEVC, native strict CPU rendering and exact pose dependencies.
Main and Main 10 outputs can use the same certified 8-bpc render. Main 10
keeps its ten-bit conversion and sample entry throughout the job. A deep
render with direct float-to-ten-bit conversion stays outside this proof.
Keep the eight most recent freshly encoded groups. Compare the destination
with all surviving sources in one classification per chunk of at most 64
samples total. Slot numbers are local to that call. Discard a source on
the first disagreement. Only a complete agreement can replay packets.
A miss enters the window with its absolute fresh packet offset. Hits
advance output time only. A short tail stays fresh. An uncertain proof
or the 50 ms planning limit ends discovery. The current classification
may finish after that limit, in which case its result is discarded.

For example, repeating A B C D twenty times could require four group
encodes instead of eighty. This assumes aligned groups, identical inputs,
enough packet memory and timely proofs. Retaining more source packets
can exhaust the budget earlier, including in a sequence where a smaller
window would have replayed a nearer match. Compare memory and time on
unique motion, nearly equal groups, long intros and late interruptions.
A plain audio-only layer can qualify when it has no visual dependencies.
The destination audio encoder continues through each splice.

A one-frame opacity pulse between matching endpoints must keep the group
fresh. Audio is independent and advances on the destination timeline in
splice mode. Never copy sound from the seed. Reject on one stale sample,
wrong colour, seek error, audio gap, wrong duration, delayed packet or
post-cancel publication. Compare against ordinary export with non-periodic
sound, odd tails, high motion and long GOPs. Retire the rule if it misses
the target on repeating cards or regresses ordinary exports materially.

## Reporting

Count planned replay after admitting the packet buffer. Count a replayed
picture after the mux accepts the sample. Keep this count separate from
disk hits in the render log and queue timing, even if a later storage
refusal makes the rest of the movie fresh. A planned hit never proves
that the file was delivered. Final status determines publication.

## Long intros with animated solids

The solid splice planner keeps the most recent whole fresh groups that fit
in a 256-picture window. It continues looking after that window fills.
Each recorded hit names an absolute fresh packet offset, so replacing
a comparison slot cannot redirect earlier hits. A partial tail stays fresh.
The separate whole-period experiment still needs a period of 256 pictures
or fewer.

For example, nine distinct introductory groups of 30 pictures followed by
121 repeats of a new group have 130 groups in total. If every proof and
packet check passes, ten groups need encoding. The other 120 still pay
for planning, packet handling, destination audio and muxing. This is a
work count. Wall time is unmeasured. On unique motion the planner now
compares more inputs, up to the existing 4,096-picture limit.

## Cold queue exports

A GPU adapter and layer or disk caches may be attached. The compositor
must already have selected the CPU before planning. An undecided or GPU
job stays on its ordinary path. The period switch covers eligible solids.
The splice switch also permits the broader exact comparison for supported
shapes, fixed titles and audio-only layers when exact holds are enabled.
Replayed pictures never replace audio from the destination timeline.

The disk schedule wins whenever it supplies any part of the movie. Only
one fresh run spanning the whole timeline can use in-movie replay. Seal
disk capture before a repeated group and resume at the next fresh frame.
Undrawn destinations have no record of source-file reads. Their packets
go directly to the mux and are never published under new disk keys. An
equivalent disk key may still match a fresh group on a later export.
Compare cold, partly warm and fully warm jobs separately. A cold win may
leave fewer distinct disk entries for an edited export.
