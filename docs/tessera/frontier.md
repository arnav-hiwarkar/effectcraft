# Deadline export with separate whole movies

## Hypothesis

A caller who can use a cheaper full-span preview may get a useful movie sooner
by spending one small pass before the requested delivery. With a preview cost
D, delivery cost F and remaining budget B, the interesting case is D < B < F.
If F fits but D + F does not, the preview can cost the caller a delivery.
Choose the passes explicitly and allow direct delivery with no preview. Compare
wall time to first complete movie and to delivery separately against direct
continuous export. This is an unmeasured availability hypothesis. Every pass
pays for its own render, audio, encoder drain, mux and publication.

## Failure case

A singleton can reach 1/1 before a writer has opened. Cancellation, failed
validation or a full disk can still prevent delivery. A cut also changes rate
history and can split an audio sample or a delayed picture. Even a complete
preview cannot supply the missing detail of a full render. Overwriting that
preview in place could expose a mixed file or lose the only usable version.

Use complete continuous exports of the same composition and span, in caller
order. Stage each privately. Admit only when the caller's estimate fits, poll
during progress, then gate publication again after finalization. Publish to a
fresh name without replacement. Only the designated final job can fulfill
delivery. Preserve each earlier success even on a later error or cancellation.
A deadline is cooperative. Blocking work can overrun it and no arbitrary
budget guarantees even one movie.

## Kill criteria

Reject on any partial handoff, preview counted as delivery, changed settings,
overwrite, lost earlier file, or new commit started after a stop. Challenge
zero budget, late cancellation at 100%, failed drain, slow storage, destination
aliases and a name appearing during export. Independently decode and seek
each published file through its last frame and verify audio, timestamps,
geometry, colour and alpha against that job's continuous baseline. Include
fractional frame rates, tiny spans, keyframe boundaries and changing footage.
Drop the availability claim if paired runs show no earlier useful output.
Record missed deliveries, tail latency, bytes and peak memory, including the
extra pass. No measured speed, quality ordering or hard real-time guarantee.

## Calling the native API

Pass `export_frontier_async` a vector of preview passes, a separate delivery
pass, one duration budget, a shared `Cancellation` and a callback. Each
`Pass` owns its `Job` and a positive duration estimate. The caller chooses the
quality order and the exact final settings. The scheduler stops at the first
pass that cannot run. Return false from the callback to stop further work.
Use `Event::Published` for immediate handoff and `Outcome::frontier()` for
the last published movie. Check `delivery_fulfilled()` separately.

Use strict footage, errors-only logging and distinct unused file names in
existing trusted directories on volumes supporting hard links. Keep inputs
and directories stable. Sinks, sequences, timeline staging, storage overflow
and additional log outputs are unsupported. Each pass streams to a private
directory beside its destination. A hard link publishes the finalized movie
without replacing an existing name. Cleanup failures are logged and may
leave private files. This does not provide crash recovery.

The last budget check precedes that filesystem operation. If it returns
late, the receipt includes the complete file with its publication time and
reports `Deadline`. The job stop flag is polled cooperatively. For a stop
that waits out a concurrent commit, use `Cancellation::cancel`. No callback
runs while that commit lock is held.
