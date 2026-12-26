# WebM cluster streaming

**Unmeasured.** The comparison point is `c2d61cba8013ad6650a25ef8911726b476b4513d`. The source and tests on this branch have not been built or run.

## Where copies go

The previous muxers built a block, appended it to a body and wrapped the body in a Cluster vector. Grouped colour passed through one more vector. Auxiliary alpha passed through BlockMore, BlockAdditions, BlockGroup, the body and the Cluster.

| Encoded bytes | Previous staging appends per byte | New staging appends per byte |
| --- | ---: | ---: |
| S, simple VP9, AV1 or Opus | 3 | 0 |
| D, VP9 colour with auxiliary alpha | 4 | 0 |
| A, auxiliary alpha | 5 | 0 |

The predicted reduction is `3S + 4D + 5A` bytes of explicit appends before the destination. At final assembly the old inputs, body and Cluster held three copies of the group's payload in total. Intermediate alpha vectors could raise that peak further. The new writer retains the encoded inputs and a bounded stack layout. Stable sort scratch, cache copies, vector capacity, overlapped work and the final output are outside this count. A memory destination still stores the movie.

## Byte layout and failures

The writer stable-sorts by millisecond and track once. The first pass sizes each element from the inside out. Each marked size uses the shortest width excluding all-ones values. The whole Cluster must fit in the prospective Segment before output begins. The second pass reconstructs one layout at a time, combines adjacent headers on the stack and borrows colour, audio and alpha slices directly. A group writes its optional signed ReferenceBlock between colour and BlockAdditions. A present empty alpha packet still creates an addition.

The Segment count advances only after all writes succeed. A refusal can leave a prefix in the private output and consume budget. It propagates through the existing export cleanup path. The writer neither retries a failed cluster nor publishes it. The fixed eight-byte Segment rewrite, final seek and finish stay in the existing output abstraction. Group boundaries, cancellation points, cache ownership, audio timing and GOP calls are unchanged.

## What could disprove the benefit

For C clusters, N simple blocks and G grouped frames, calls to the destination's `write_all` increase from C to `C + 2N + 4G`. Extra flushes around large packets, budget locks, growth and the second layout pass can cost more than the copies saved. Compare native buffered files and budgeted memory sinks separately. Measure elapsed time, write time, peak RSS and cancellation latency on paired runs of the same scenes.

The unit test source compares synthetic packets with the prior staged layout, including nested size transitions, ties and cross-group references. A short writer interrupts, refuses or stops making progress at each byte offset. The integration test source covers multi-cluster VP9 RGBA and AV1 with a fractional-rate Opus tail, exact and short budgets, Segment size and cancellation. Before adoption compare complete fresh and replayed files against the pinned build, including RGB and alpha, and exercise native failure cleanup. Reject a byte mismatch, premature delivery, lost error or material performance regression.
