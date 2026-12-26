# Process 5 — native packed histogram actor

**Unmeasured.** This is a source-only experiment. No build, check, test,
benchmark or CI result is available.

## Hypothesis and source finding

A single native device owner may let a producer overlap CPU work with
composition, 4:2:0 conversion and histogram collection. Compare against direct
packed submissions with the same lookahead. A full-frame download would be
an unfair baseline.

At b8ec419e2, gpu/src/yuv/lease.rs already binds a consumer to a context and
pool generation. Its histogram counts the active codes of odd-sized planes
at either depth. PackedSubmission::try_finish starts its deadline on first
poll and yields a private GPU buffer only after the queue fence. A second
copy and map must complete to deliver those counts to the CPU.
GpuContext::map_readback already handles timeout, retirement and unmapping.

## Objection and design

The only thread able to poll can deadlock waiting for a result slot or the
next message. Reserve a command and a private reply slot together, poll
outstanding fences and maps even after the final request, and sleep when
empty. Keep credits through abandoned work and unread or retained results.
After dispatch, cancellation suppresses delivery while the owner drains the
fence. Retire the generation on device failure. Never retry implicitly or let
an old callback signal a replacement job.

Use one project snapshot, source provider and format per actor. A native
caller explicitly opts into histogram analysis. Existing render and export
paths remain available on refusal. This does not import an encoder surface,
provide a deferred renderer, or move the application onto this thread.

## Later kill test and risk

Alternate at least five paired runs per workload with the same adapter,
scene, depth, background, lookahead and final drain. Record queue delay,
submission latency, end-to-end p95, peak live slots, CPU use, device memory
and wall time including startup and teardown. Include dense 4K at 60 fps,
odd sizes, dither, a tiny static scene, slow footage and unsupported content.
Reject promotion if median wall time fails to improve, if p95 enqueue to
submit exceeds the frame interval on dense 4K, or if bins differ from the
same GPU planes. Compare flat fields against CPU codes and check the existing
CPU parity tolerance on mixed scenes.

Stall the first reader, drop tickets during both GPU phases, send one last
request with no follow-up, refuse over-capacity work, inject loss and restart
while old replies survive. Any hang, stale success, crossed reply, leaked or
prematurely reused credit kills the path. CPU source callbacks can stall the
single owner. Credits bound frame count and fixed result storage, excluding
the project, provider caches, renderer working set and driver allocations.
