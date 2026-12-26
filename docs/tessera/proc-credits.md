# Stage byte credits for export admission

## Hypothesis and source findings

Unbuilt and unmeasured. A native export may reduce peak memory by fitting
its render batch to the remaining capacity at each stage before starting
work. Concurrent exports and extra retained buffers would compete for the
same credits. A permanent one-frame window can sacrifice overlap.

On base `b8ec419e2`, `admission::reserve` accounts for float surfaces and
conversion, including movie overlap. It grants at least one frame even
above the shared estimate. Sequence, GIF, ISO movie and both WebM paths
keep a window through their batch loops and final writes. WebM collects
packets across partial batches until the **original** group ends. MP4
can delay output and render the next batch beside the encoder. The GOP
queue separately reserves a watermark before packet capacities are known.

## Objection and design

Two jobs can hold the last inputs while each needs more space for output.
A delayed encoder can need several submissions before releasing anything.
Reserve a complete vector in one nonblocking attempt before dispatch.
Include overlapping inputs, drain allowance and whole WebM group storage
even after cutting the batch. Keep the grant until the window drops. Never
wait for a callback or resize live work on a budget cut. Extra work must
acquire its own capacity before allocation and retain the permit until the
last consumer retires. Fall back immediately when it cannot do so.

With `EFFECTCRAFT_STAGE_CREDITS=1`, try smaller batches down to one.
If even that fails, report the refusal and keep the legacy one-frame
progress exception, charged to the existing shared estimate. Without the
flag and on WASM use ordinary admission. Keep the group clock, tail,
replay boundaries, errors and cancellation with the existing callers.

## Limits and later rejection criteria

Receipts describe reservations. They cannot prove an RSS bound. Packet
sizes, codec delay and scratch, GPU and driver memory, effects, caches,
audio, retained output files and GOP queue overshoot need independent
measurement. A conservative estimate can also starve parallel work. The
one-frame exception can exceed a limit across several concurrent jobs.

Compare enabled and disabled runs on dense motion, stills, crop and resize,
fields, 4K deep video, VP9 alpha, short final groups and delayed encoders.
Record stage peaks, minimum free credits, refusals, fallbacks, wall time
through drain, peak RSS and outstanding capacities after cancellation.
Stress concurrent and nested exports, shrink below live usage, stall mux
and disk, fill the disk, inject encoder failures and cancel mid-flight.
Reject on deadlock, starvation, leaked or double-returned credits, drift
in pictures, packets, audio or group timing, changed error handling, or
over 2% dense-scene wall regression. Reject any memory-bound claim if
attributable peak usage exceeds the credits or grows with timeline length
at fixed limits. No builds, checks, tests or benchmarks run in this lane.
