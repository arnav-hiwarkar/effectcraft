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
