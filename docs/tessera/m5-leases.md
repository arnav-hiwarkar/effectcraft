# M5 packed movie readback

## Hypothesis and source finding

At 017edb326, export's queued_planes reaches start_planes for byte RGB and
float Main10. Both dispatch yuv420, copy the entire storage buffer to staging,
then map and copy active rows into the encoder's owned Y/U/V vectors. The
shader reserves eight luma samples and four chroma samples per invocation,
even at a short edge. A full pool falls back to uncharged one-shot pairs.
The local compute consumer has a separate, public eight-sample stride contract.

Where a native device enables mappable primary buffers, mapping the producer
itself should remove one explicit full-frame buffer copy. For other devices,
round each movie plane row only to a storage word and copy contiguous planes
as a unit. Keep the byte dither and float Main10 math separate. This is a
source-only hypothesis. No performance or parity result is available.

## Counterexample and bounds

Cancelling a map can deliver a callback before the last GPU write. Never
return a cancelled buffer to the free list. Keep a separate queue reference
to its reservation through completion, plus the reader's reference through
view destruction and unmap. A trim must invalidate reuse across generations.
The movie path must still deliver a valid outstanding frame after cache trim.
Bound live storage, staging, private compute results and 32-byte parameters
together at 256 MiB, including row padding. Preserve three reusable slots and
allow at most one extra charged one-shot movie submission inside that cap.
Refuse further work without waiting for a slot owned by the same producer.
Host vectors, renderer textures, driver allocations and other devices have
separate lifetimes outside this pool.

A 97 by 61 picture has 49 by 31 chroma. No two invocations may write the
same word. Count actual padded storage writes, staging reads and writes,
mapped span and active host reads and writes separately. A mapped span is
an address range, not another known copy. Mapping and driver traffic remain
unknown. The helper protocol and independently pitched encoder surfaces
can still require further reads, writes and repacking beyond this boundary.
Same-queue compute supplies no evidence of external import or completion.

## Risk and rejection criteria

Host-visible storage can slow GPU writes. Compare both routes at the same
depth, background, lookahead and adapter, including cold allocation, drain
and cancellation. Reject if a dispatched write crosses a row, any padding
enters host pictures, readback exceeds the packed word-aligned layout,
traffic goes uncounted, or lease reuse precedes completion. Exercise a full
pool, stalled reader, failed map, trim, loss and restart. Reject any hang,
stale result, excess live charge or change against existing CPU tolerances,
especially at odd edges and adjacent sub-byte greys. Do not promote a route
that regresses end-to-end time or memory on its intended devices.

## Implemented boundary

Both comp_frame_yuv420 and comp_frame_main10 reserve before the render
walk and request the map at submission, including the overflow picture.
The device feature MAPPABLE_PRIMARY_BUFFERS permits STORAGE with MAP_READ.
A supplied device with that feature skips staging. The stock headless
descriptor at the base revision requests no optional features and keeps
the staged route. Slot planning remains conservative for both routes.
The host still takes ownership of three vectors. No helper ABI changes
or external encoder leases are involved.

GpuContext::packed_movie_traffic() snapshots cumulative logical bytes for
the context. Use isolated jobs or account for concurrent submissions.
For W by H, let S be one or two bytes per sample, C = ceil(W/2) × ceil(H/2),
and round each row up to a four-byte word. The active size A is
S × (W × H + 2 × C). The mapped size P adds at most three bytes per row
of each plane. An accepted conversion submits 16 × W × H texture bytes
(16 × 4 × C for repeated-edge mean chroma) and P storage writes. Staging
adds P reads and P writes. Reading all planes adds A host reads and A
host writes. A discarded map adds no host plane copies. A map request
counts P toward transfer_stats and map_bytes even if discarded. Geometry,
control data, implicit initialization, cache effects, driver transfers,
protocol copies and helper repacking are outside these pixel counters.

At 3840 × 2160 the explicit staging pair accounts for 24,883,200 bytes
at eight bits and 49,766,400 bytes at ten bits per picture. These numbers
are derived from layout alone. Regression cases are authored only.

## Device selection

The native headless device previously never requested the feature. Set
`EFFECTCRAFT_GPU_DIRECT_MAP=1` before creating the context to request
mappable primary buffers on an adapter advertising that capability. An
unsupported adapter keeps staging. An externally supplied device keeps its
original features. A discrete GPU may pay more for storage placement than
it saves on the explicit copy. Compare submitted and cancelled jobs on
both memory architectures before changing defaults. Bus cost is unknown.
