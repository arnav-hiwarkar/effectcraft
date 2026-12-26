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
closed Main HEVC, native strict CPU rendering and exact pose dependencies.
Pair each candidate sample with the corresponding sample of group zero in
the same proof call. Local class numbers have no meaning across calls.
The first mismatching or uncertain group and all subsequent frames return
to fresh encoding, including a short tail. Limit proof effort by elapsed
time between small calls and by frame count. A timeout grants no hit.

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
