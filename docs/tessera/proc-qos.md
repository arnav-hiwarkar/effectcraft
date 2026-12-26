# Export admission by work class

## Hypothesis and source finding

Unbuilt and unmeasured on base `b8ec419e2`. A foreground export should
wait at most one already admitted lower-priority shard for a shared
resource. Dispatching at the credit boundary could preserve that latency
while allowing idle work to make progress. This is a contention hypothesis.
A dedicated export on an idle machine may see only overhead.

In `crates/export/src/admission.rs`, `reserve` deliberately charges at least
one frame even when the remaining budget is zero. The window also spans
more than a shard. Reusing that policy alone would let optional work start
without headroom. In `gop/budget.rs` the packet watermark allows an unknown
first pass. Neither estimate is a hard byte grant for a speculative shard.

## Counterexample and scope

Strict priority can starve a background queue. Promoting the whole old
queue can delay a new foreground request by many shards. Give one old
eligible request a turn, then return to priority order. Age by successful
grants, so repeated polling while a stage is full earns no turns. Reserve
queue space for foreground arrivals. A foreground job registered outside
the queue must also suppress ordinary lower-priority dispatch.

Share one bounded scheduler per contended resource. Queue descriptors
only. Take a stage permit before starting a single shard and retain it
through the last consumer, including cancellation and error drain. Remove
cancelled waiters immediately. A continuation competes again at the
boundary. Never wait holding a partial set of credits. Keep the ordinary
export path available. Registration by the export host and use of the
scheduler by workers are separate integration points.

## Risks and later rejection criteria

One long shard, a stuck consumer or a caller bypassing admission defeats
a wall-time bound. A permanently oversized request cannot make progress.
A foreground guard without scheduled completions supplies no aging clock.
Independent queues cannot coordinate their grants. This design covers a
single resource at a time. It cannot bound process RSS or impose OS,
GPU, codec or disk priorities. Serial dispatch may cost throughput.

Later compare matched exports alone and with preview, speculation and
thumbnail backlogs. Include repeated foreground arrivals just after a
grant, an entire aged backlog, continuous mixed demand, oversized requests,
a full queue, nested guards, exhausted credits, a stalled writer, delayed
encoder drain, cancellation before and after admission and worker errors.
Measure request-to-grant delay in lower-priority shards and wall time,
maximum eligible wait by class, queue depth, held bytes after drain and
end-to-end elapsed time including output publication. Reject if foreground
waits behind more than one lower-priority shard, a continuously eligible
waiter starves under continuing grants, a cancelled waiter starts, a credit
leaks or returns early, output changes, or bookkeeping adds more than 1%
wall time on uncontended runs. No performance or correctness result yet.
