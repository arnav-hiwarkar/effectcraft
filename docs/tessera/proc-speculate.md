# Idle preparation of closed video groups

## Hypothesis and source finding

An editor that can predict a dirty group can move some rendering and encoding
before the export click. Measure click-to-delivery separately from total work.
Nothing here has been built, timed or validated.

The movie writer in `encode.rs` already takes complete groups from
`kept::Runs`. The fixed action in `kept/merkle.rs` binds the initial encoder
description, output settings, renderer and ordered picture keys, including
both fields. A key frame alone cannot reset bitrate debt. Use the same action
for each aligned software HEVC or AV1 quality group, including a final tail.
The host selects the group, supplies a live edit generation and explicitly
grants idle time and power. Keep ordinary export available on every miss.

## Objection and design

An edit can arrive after the last progress callback, while a cache write is
still in flight. A cached source stamp can also miss a nested LUT. Keep the
scratch movie in a bounded strict sink, write packets only to a private
temporary cache, drain it before handing out a ticket and rederive the
action on use. Require complete empty read logs and exclude enabled effects
even in nested comps. Never merge this cache into a session cache. Only a
successful foreground export's actual replay counts as a hit.

Check cancellation, idle permission, power and foreground demand at admission,
progress and handoff. Bound the unit of non-preemptible work to one group,
with a frame and geometry cap. Background codec calls can still delay the
foreground. The renderer's working set is content dependent. Count abandoned
work separately, including cancelled attempts, and do not infer energy from
elapsed time. The host must advance its generation for edits and reloads.

## Bounded lookahead

A native host can call `Speculator::prepare_ahead(job, start, groups, revision,
allow_battery, sample)` on an idle worker and pass the same speculator to
`export` on click. Ordinary exports do not initiate idle work. Both preparation
methods replace the previous prediction. A true return means that at least
one group is ready. The next group may have been refused or interrupted.

| Limit | `prepare` | `prepare_ahead` |
|---|---|---|
| Aligned groups visited | One | Up to 16, one at a time |
| Output pixels across all visits | 8 × 2²⁰ | 128 × 2²⁰ |
| Output pixels per picture | 8 × 2²⁰ | 8 × 2²⁰ |
| Frames per group | Up to 240 | Up to 240 |

For example, 50 HD pictures at 1920 × 1080 need 103,680,000 pixel visits.
One such group fits the lookahead budget. Two exceed it. Never truncate
a group to fit. Use one-frame render batches for any group larger than
the original work allowance. The encoder can still overlap the next
picture, and codec scratch, caches and effects have independent costs.

Keep one 64 MiB private spool for the prediction and reserve 16 MiB of
write credits for each strict movie sink through drain. Require the host
to report 512 MiB spare memory and 64 MiB spare disk at each admission.
The 120-second lifetime starts before the first group. A revision change,
stop or error discards the whole prediction. Loss of idle permission can
leave earlier groups available. Only drained and verified actions enter
the reader's candidate set, even if a cancelled writer queued another file.
The first action must still match at handoff. A mismatch falls back to
ordinary export. The movie planner independently checks each actual group.
Audio is produced on the foreground path.

A repeated action only needs one capture. `prepared` counts distinct
prepared groups per prediction. `replayed_frames` counts every delivered
occurrence. `wasted_frames` includes abandoned progress and groups never
used by a successful export, including the unused tail of a partial hit.
`wasted` includes time outside successful group captures, such as the
cost of probing a duplicate. Measure click latency around the host call
to include the first action check and spool teardown.

## Optional lookahead limit

Call `worker.set_waste_guard(true)` to limit speculative work on an existing
native worker. The default is off. Use one worker per prediction history.
If more than 30% of the last settled ticket's sealed frames went unused,
`prepare_ahead` tries at most the first group with its usual pixel budget.
The next settled ticket replaces the score. A fully used first group restores
normal lookahead. Replacing a pending ticket counts as discarding it before
scoring the new request. An attempt that seals nothing leaves the score alone.

Read `last_unused_frames / last_sealed_frames` from the receipt. Zero sealed
frames means no history. Count each distinct capture once, even if replayed
many times. Unfinished work still contributes to cumulative waste.

A short tail can contain a large share of the encoded bytes. Independently
enable `worker.set_payload_guard(true)` to apply the same one-group limit
when more than 20% of the last ticket's sealed packet payload went unused.
This also defaults off. The receipt records `last_unused_bytes` and
`last_sealed_bytes` from verified packets even with both limits off. These
counts exclude cache headers and unfinished writes. Measure actual disk
writes and CPU time separately.

`limited_lookaheads` counts each shortened request once, even if both
limits apply. It includes requests that might have stopped early during
eligibility checks anyway. Compare last edit through publication
with and without the limit, including abandoned predictions and the cost of
preparing fewer useful groups. There is no automatic editor dispatch.

## Later rejection criteria

Compare decoded frames, timestamps, seeks, audio and output settings against
a fresh export, including short tails, fields, changed interior frames,
changed rate or profile, bitrate at interval one and an enabled nested LUT.
Race edits, cancellation, power changes and foreground arrival against
render, final progress, drain and ticket consumption. Damage or remove the
cache entry and exhaust the staging budget. Reject any stale hit, partial
publication, unbounded retention, lost error or background work continuing
past one shard. Check cold and wrong guesses as well as correct ones.
Measure p50 and p95 click latency, total elapsed time, measured energy,
peak RAM and disk usage, preemption delay and foreground throughput. Reject
a perceived win if correct guesses fail to improve median click latency or
foreground contention raises p95 by more than 5%. No benefit is established.
