# Arena 6 • software encoder input ring

Source experiment from `0b0298e95`. Read the independent AV1 backend and
Arena B challenges, the installed helper and sink notes and EXPORT-EVIDENCE.
No new timing, memory or quality measurements.

## Before implementation

**Hypothesis.** Fill the next tight I420 slot while a worker writes the
previous one to the selected installed encoder. Reuse the storage after
the write. This removes repeated adapter input allocation for producers
that fill in place. It can hide at most the smaller of fill time and write
time per steady pair, assuming other work stays fixed.

**Finding.** The existing Linux adapter already runs each CLI and parses
its output concurrently. It takes one fresh owned picture at a time. Its
worker events rendezvous with the only thread that can queue more input.
Blindly removing the one-write guard can strand that thread in a send
while the writer is waiting to report completion. A prepared picture
must not authorize output. A packet can race ahead of write completion.
Lookahead and stdout buffering can both exceed two pictures. HEVC needs
the next AUD or EOF to complete a packet.

**Falsifier.** Hold all output for 25 pictures, alternate large writes
with full stdout, then flush a singleton and a short tail at EOF. Delay
beyond the admitted window must fail under the stall deadline. Inject
early output, partial writes, bad lengths or PTS, missing or extra
pictures, failed staging, cancellation under load and nonzero exit.
Reject any hang, leak, early reuse, wrong count, damaged prior output,
memory overrun or change in picture order, geometry, colour or timing.

**Later kill test.** Compare the same pinned CLI with owned and in-place
input for byte identity and exposed wall benefit. Separately compare
each backend with the current native encoder on the same host, including
startup, render, backpressure, audio, drain, validation and publication.
Use five counterbalanced cold pairs across at least ten scene classes
including 4K, four or more overlapping rate points, independent decode,
seek, tags and luma and chroma BD-rate. Record process-tree peak and
worst scene. Stop below 1.5× geometric mean throughput or above +2%
BD-rate, on a scene below 0.9× or above +5%, or any stall or wrong count.
Exclude fallback from wins. Keep the stricter promotion gates in
[software.md](software.md).

**Scope and proof gaps.** Linux trial library only. Preserve native export
and the existing pinned bitrate recipes for progressive opaque limited
BT.709 8-bit I420. INSUFFICIENT evidence for speed or quality. The earlier
15-scene comparison was 0.9600× overall with unmatched AVC settings.
It did not measure this ring. INCORRECT to infer cross-process zero copy
from moving Rust buffers between threads. BROKEN if write completion
depends on packet arrival or the coordinator blocks on dispatch. NOT DONE
are provider pin approval, runtime settings readback, licensing, independent
validation, mux integration and live fault and performance trials.
