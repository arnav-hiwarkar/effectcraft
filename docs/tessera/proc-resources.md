# Process 7 • Movie encoder admission

## Hypothesis and source finding

At `b8ec419e2`, concurrent jobs share the two `Beside` pools, but each
H.264 encoder can start its own private pool. MOV can use several encoders
in a window and independent MP4 groups can run on separate GOP lanes.
Their local caps do not reserve capacity against a second job. Limiting
the combined demand for workers, estimated codec memory and hardware
sessions may reduce context switches and peak RSS during concurrent exports.
All effects are unmeasured.

## Objection and risk

A callback can launch another export while the first still owns its
encoders. Waiting for the parent to release a worker, a session or memory
can then deadlock. Reserve a complete vector before starting optional
work, include the caller and overlapping render work, and decline promptly
to a single encode lane. Keep existing per-job limits. Hold the grant
through codec drain and destruction without a lock around callbacks.
Keep the H.264 automatic slice layout independent of the private pool width.
Changing slices can change prediction and deblocking.

Conservative reservations may suppress useful parallelism or favour the
first arrival. An inline fallback still needs memory and a caller. Internal
codec allocations, driver threads, unrelated Rayon work and rendering
outside the overlap are not bounded by these estimates. The reservation
ledger cannot prove an RSS or OS thread bound.

## Later kill test

Compare enabled and disabled runs on four-core and many-core hosts with
single and concurrent dense movies, short clips, 4K with little free RAM,
deferred readback, and a slow first GOP. Record end-to-end wall time,
context switches, peak RSS, requested and granted widths, fallback counts
and live sessions. Reject a dense-scene wall regression above 2%, changed
H.264 packets or timestamps, or lost, duplicated or reordered output.
Race a nested progress export, cancellation during drain, failed open,
mux failure, and a reduced memory budget with simultaneous requests.
Reject any stall, partial grant, admission over a current limit, early
release, leaked reservation, or failure reported as success. Compare
actual workers with reservations before claiming a system-wide gain.
No builds, tests or performance runs in this lane.

## Native integration

Set `EFFECTCRAFT_PROCESS_RESOURCES=1` to opt movie encoding into admission.
The native `resources::try_acquire(workers, bytes, sessions)` API always
charges explicit requests. One atomic compare-exchange covers the vector.
A concurrent change can cause a conservative refusal. Dropping the unique
grant releases the vector together. The limits are available parallelism,
the smaller of the current render accountant budget and 512 MiB of
estimated encoder memory, and one session by default. Override the latter
with `EFFECTCRAFT_PROCESS_SESSIONS`, including zero to decline all sessions.
The hardware hook acquires one session, one submitting worker and two
8-bit exchange pictures before opening the provider. The grant outlives
the helper job. A separate optional grant covers overlapping render work.
The helper bounds packet and drain storage separately. Driver allocations
and external process threads remain outside the estimates.

The movie owns its reservation before software encoder creation through
final destruction. It tries narrower H.264 pools or MOV windows, then
tries without render overlap. For MP4 GOPs it reserves an upper bound for
the whole run or uses a single encoder. The bound follows the scheduler's
16-lane and 320 MiB limits and ignores temporary per-job frame caps.
Keep these estimates in sync if the scheduler changes. Replacement runs
drop their old encoders first. Debug logs give requested and selected width
limits, overlap and the reserved vector. These are ceilings, not measured
worker use. A complete refusal uses one encode lane with no overlap and no
charge. Rendering, codec-internal parallelism, WebM, and independent memory
and packet controls retain their existing policies.
