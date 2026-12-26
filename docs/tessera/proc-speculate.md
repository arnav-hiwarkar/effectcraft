# Idle preparation of a closed group

## Hypothesis and source finding

An editor that can predict a dirty group can move some rendering and encoding
before the export click. Measure click-to-delivery separately from total work.
Nothing here has been built, timed or validated.

The movie writer in `encode.rs` already takes complete groups from
`kept::Runs`. The fixed action in `kept/merkle.rs` binds the initial encoder
description, output settings, renderer and ordered picture keys, including
both fields. A key frame alone cannot reset bitrate debt. Use the same action
for one aligned software HEVC or AV1 quality group, including a final tail.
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
