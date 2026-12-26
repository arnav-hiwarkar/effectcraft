# Packed GPU readback in EffectCraft

## Hypothesis before implementation

At `cf5ad2510`, the compositor submits packed 4:2:0 conversion and a copy into
staging, then requests a map only when the exporter consumes the picture.
A steady stream of equal-size frames should need fewer GPU buffer allocations
if completed storage and staging buffers can serve the next frame. Requesting
the map immediately after submit lets subsequent queue activity deliver its
callback before consumption. Keep the existing wait at finish, its deadline,
the caller's frame order and the owned host plane interface. No speed result
or reduction in transferred bytes is assumed.

## Counterexamples

A producer can hold several pending pictures before consuming any. Waiting
for a free buffer in that producer can deadlock. A 7680 × 4320 ten-bit pair
uses 199,065,600 bytes. A hard 256 MiB limit on all active pairs would reject
even the second frame and could cause a much larger float readback. Bound
active slots separately from idle retention. Encoder backpressure can last
longer than the readback timeout, so only start that clock at consumption.
Dropping a pending picture cancels its map but does not prove completion of
the submitted copy. Keep the charge until completion, discard the buffers,
and never let a late callback recycle them. A device reset or trim must
prevent old buffers from entering a new pool.

## Kill criteria

Reject reuse on any mapped or unfinished slot, stale bytes after a parameter
or size change, double unmap, changed order or depth, lost failure reporting,
a new wait, growth beyond the slot or idle byte bounds, or success on known
device loss. Compare odd and aligned sizes at both depths, dither and mean
chroma, reverse completion, cancellation, failure, trim and delayed consumers.
Count allocations, fallback frames, transfers, peak device and host memory,
and whole-export time against the same adapter and encoder before drawing
performance conclusions. Discard timing rows with unintended fallback.

## Boundary with hardware encoding

The shader produces padded planar Y, U and V. The host reads these as three
owned planes. Ten-bit samples occupy the low bits of 16-bit words. The
external helper takes tightly packed eight-bit host planes through file
slots. Its VideoToolbox path interleaves chroma in a pixel buffer. Neither
the working RGBA texture nor a local queue index is a shareable encoder
surface or a cross-process fence.

A native bridge needs a negotiated producer and consumer on the same physical
device and generation, exportable allocations with agreed usage, dimensions,
pitches, offsets, colour and layout (interleaved UV for NV12, high-aligned
codes for P010), secure handle transfer and synchronization in both directions.
Reserve credits before producing. Pin each surface through producer completion
and explicit consumer release, including delayed frames and repeats. Packet
arrival, frame end and file-slot acknowledgements cannot substitute for release.
Refuse incompatible sessions before submission. On reset, cancellation or
helper loss, quarantine uncertain leases and abort the submitted stream.
Require evidence from the actual backend and a matched-quality comparison
with its host-copy path before claiming hardware gains.

## Implementation and limits

Each context can lend up to three reusable sets with a combined logical
payload of 256 MiB, including idle sets, submitted reservations, padded storage,
staging and 32 bytes of parameters per set. An exact byte-size match reuses
the large buffers. Only an exact parameter match also reuses the uniform.
The kernel overwrites every packed word, including edge padding. The bind
group and source view remain local to recording.

If the next set cannot fit, the frame takes the original one-shot packed
route with mapping at consumption. It never waits for a pool slot. These
allocations remain subject to the exporter's concurrency and device limits.
The pool limit excludes them, host planes, allocator overhead and driver
retention. The existing memory estimate and cleanup include the pool.

For pooled frames, submission queues a map and registers a separate queue
completion callback. Both the consumer and queue hold a reservation. An
abandoned map loses its buffers and the queue keeps its charge until done.
Successful mapping proves the copy completed. Only after copying out the
rows, unmapping and checking device health can the consumer recycle the set.
Cleanup advances the generation so late returns cannot refill the cache.
The existing readback wait and device retirement paths remain in use. A
shared-device owner must still forward failures. Browser and deferred
rendering have no new readback path.

The GPU trace for a submitted packed read reports padded bytes, whether
mapping was queued and whether the storage and staging buffers were reused.
It measures submission only. The same device copy and host read remain.
No hardware surface, backend selection or export scheduling change is
implemented. The queued ticket and map guard adapt the earlier EffectCraft
GPU ring work at `e6157bbcd`. This branch has source-level regression cases
only. No build, tests, benchmarks or hardware measurements were run.
