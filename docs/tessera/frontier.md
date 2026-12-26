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

## Choosing a delivery preset

Use `frontier::ranked::export_autotuned_async` only when the caller explicitly
allows different H.264 bytes and picture reordering. It chooses one preset for
the entire stream. Target bitrate, key interval, render settings and the
original output module stay fixed. Speed disables B pictures. The slot in
forecasts, progress and receipts identifies Speed (0), Balanced (1) or
Quality (2). Check `Tuned.selected` and `Tuned.outcome.delivery_fulfilled()`
separately. An attempted preset may fail before publication.

Each predictor call sees the exact candidate job. Supply one point per shot,
using actual or estimated GOP payload bits and total squared Y, Cb and Cr
error in the encoder's 8-bit sample domain. The supplied pass estimate is a
common minimum for all presets. Include rendering, readback and publication
in the all-in cost and give a positive uncertainty margin. After prediction,
discard expired estimates and points outside the remaining time, video work,
bit or shot limits. Among feasible points minimize total error, then payload,
then time. An exact tie preserves the original preset where possible.
This order excludes a slower, larger point at equal predicted distortion.
Preset names and nominal bitrate do not imply a rate or quality ordering.

For repeated exports of one immutable job, the optional
`ranked::calibration::calibrate_async` runs three private, independent
exports and measures wall time, encode work, actual GOP payload bits,
decoded sample error and peak error. Supply the most restrictive class in
the entire composition. Declare one shot per GOP for delivery, including the
short tail. A predictor can then call
`profile.forecast(request, valid_for, margin, audit.max_error)`.
Lifetime starts at the first trial. Keep the project, machine, storage and
load stable. The profile checks project identity, settings, span and rate.
Only total encoder work is timed. The split across GOPs serves the additive
work budget. No per-GOP timing inference is used to switch presets.

Calibration is optional and expensive. Charge `profile.elapsed` even when
all candidates miss. For calibration cost C, direct wall time D and tuned
wall time T including audit, savings require D > T and more than C / (D − T)
similar deliveries. On truly identical requests compare with simply reusing
the completed movie. One trial per preset cannot characterize timing jitter.
A single cold request has no established speedup.

Admission needs silent generated CPU H.264 and enough reference memory for
every picture. The final staged decode checks actual per-shot error, peak,
group payloads and total video budgets. An expired forecast, bad sample,
failed audit or missing measurements cannot authorize an unchecked fallback.
A measured limit is distinct from a guarantee of perceptual equivalence.

### Evidence still required

Pair with fixed Speed, Balanced and Quality at multiple rates on the same
machine. Measure cold and amortized wall time, misses, peak memory, actual
payload and decoded quality over common quality support. Reject a slower
and larger result at equal quality on any scene. Evaluate per-plane error,
worst crops and independent decode and seeks. Time the reference cache and
audit too. Report abstentions separately from wins.

- Try generated cards and moving solids first. Highly repeated frames may
  make audit cost dominate. Challenge motion and an off-grid scene cut.
- Check mixed demo, text titles, footage and heavy effects as refusal controls
  whenever the source or semantic proof fails. No forecasts for unknown,
  logo, face or text classes.
- At 4K, 256 MiB fits at most 21 distinct UHD 4:2:0 pictures before overhead.
  Test the memory boundary and a short eligible span separately.
- Alpha, true 10-bit delivery, padded odd dimensions, audio and hardware
  routes are out of scope. Require explicit refusal and no output.
