# Arena 1 • advisory priors at submission

For the later software codec consumer and stock AV1 input reuse, see
[HEVC search and held input advice](hint-oracle.md).

## Hypothesis and finding before implementation

On base `0b0298e95`, a display-indexed solid prior could help an encoder
order its search. A sampled row hint could also avoid some VP9 colour
conversion on RGBA input. Speed and quality effects are unmeasured.

[Movie priors](priors.md) already reach the movie trait. WebM AV1 and VP9
have their own serial and parallel submissions. AV1 takes prepared planes,
VP9 with alpha still converts packed colour, and the hardware job currently
takes only Y/U/V. Neither WebM encoder exposes a motion or quantizer input
here. The [v1 helper](hardware.md) has no prior channel. There is no
evidence of codec search savings on this head.

The independent agy-roi attack gives a falsifier. A moving title exposes
its old footprint and an unchanged caption can sit on moving noise. A
display predecessor may differ from the reconstructed reference after
reorder. Applying a stale QP map can also change later rate debt. In
[earlier evidence](../../EXPORT-EVIDENCE.md), run 51950032399 rejected
28/48 and 29/48 VP9 and AV1 settings. Run 51949790830 found 20 changed
decoded frames per trial on each of grid and footage under a different
revision policy. Neither measures this proposal.

## Scope and risks

Use the existing native opt-in `EFFECTCRAFT_ENCODER_PRIORS=1`. Generate
advice only at fresh submissions with the absolute display index, including
held inputs and GOP lanes after cache gaps. Leave replay, packet counts,
timestamps, progress, cancellation, deadlines, drain and publication alone.
Keep the existing cache identity only while all bytes stay identical.

* For VP9, require complete byte equality of final RGBA row pairs within
  one even-height picture before repeating their mean-colour conversion.
  Keep the alpha encoder independent. A late blue or alpha edit can fool
  the probe. Reject incomplete pairs and stale index or dimensions.
  The extra scan can lose on dense images. Bound it to one picture with
  no frame history and only one converted pair of extra storage.
* Report unsupported scene advice at each WebM adapter. Leave AV1 depth,
  VP9 alpha, colour, field order, key requests, QP and all references intact.
* Let a hardware job receive analytic advice with the full input in one
  submission. Default to explicit refusal of advice with ordinary submission.
  No new helper messages, retries or provider switches on failure. A provider
  must preserve stock decisions and account for its own reordering.

## Falsification and proof gaps

* **INCORRECT** to equate a mask, row probe or stillness with codec skip
  permission. **BROKEN** as a proof of quality, decoder agreement alone
  missed historical chroma and size failures.
* **INSUFFICIENT** evidence for promotion. Later compare stock, disabled,
  refused and enabled on the same build. Include RGB, alpha, odd edges,
  10-bit, chroma-only edits, fields, cuts, long holds, reordered packets,
  interleaved jobs, cache gaps, provider errors, cancellation and flush.
  Kill on any plane, packet, timing, sync, audio or independent decode drift,
  any duplicated or lost submission, or a changed failure/publication outcome.
* **NOT DONE** here are builds, tests, hardware trials and the oracle study.
  Run at least five alternating pairs per scene at four or more overlapping
  rates, including dense motion, noise, graphics and stills. Compare full
  search with an oracle supplying the winning decisions at the live coding
  position, preserving reconstruction and bookkeeping. Include preparation,
  verification and drain, report per-scene medians, worst regression, peak
  memory, actual bytes and Y/U/V BD-rate. Count refusals at their real cost.
  Kill below 1.3× broad geometric mean encode speed or above +2% BD-rate
  on any scene. Measure whole exports separately. Hold until proven.

## Reading the implementation

Enable debug logging for `effectcraft_export` to see per-input receipts.
Trace logging includes the generated solid advice. A cached packet or a
frame without advice generates no receipt. Parallel messages can arrive out
of order. The Arena A counterexample is a one-pixel rightward step at a GOP
start. The resulting (−4, 0) quarter-pixel suggestion points to a display
sample that this worker might never have encoded.

* WebM AV1 passes the advice to the default movie trait implementation.
  AV1 and VP9 decline search advice. VP9 reports verified row count and
  converted row count on a conversion hit. Only packed RGBA with at least
  two identical complete pairs can hit. Prepared planes bypass this work.
* `HardwareJob::submit_with_priors` is an in-process hook for analytic
  advice. The opened job supplies dimensions. Zero motion means predicted
  stillness, missing motion means unknown, and a cut can lack a visible
  region. A false return consumes the picture and declines the advice.
  A true return is a provider claim only. Existing jobs call ordinary
  submit once and return false. No bundled hardware consumer uses advice.
