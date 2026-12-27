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

## Sharing encoder inputs and auditing ranked previews

These are native Rust opt-ins. The ordered and forecast-only entry points keep
their previous policies. No speed or visual result has been measured.

Use `frontier::export_shared_async` with the same passes as the ordered API
and a cache byte limit before the time budget. It can carry exact 8-bit
4:2:0 encoder inputs from a completed preview through later previews and
delivery. Every movie still has its own continuous encoder, audio, muxer,
progress and fresh destination. No viewer pixels, public files or earlier
rate decisions supply pictures. Read `Publication::shared_frames` separately
from encoded packet hits.

All passes must use one immutable project, composition, sample clock, render
settings and output module apart from names, paths, H.264 preset and bitrate.
The source must be empty or pass the restricted generated solid and shape
proof. No attached accelerator, expression host, external encoder, layer
cache, persistent packet cache or proxy. Ordinary ordered rendering remains
available when sharing is ineligible. A missing, oversized or unproven picture
prevents the entire cache from being read. A later pass never borrows a
prefix and guesses the rest.

Reserve a slot index for at most 65,536 frames and room for complete plane
sets within the caller and job limits, the common accountant, one quarter
of known free memory on the delivery job and 256 MiB. An ordered pass can
share consecutive times that already own the same immutable allocation.
A distinct allocation costs another slot even for equal pixels. With 4K UHD
at 12,441,600 bytes per packed frame, 256 MiB admits at most 21 distinct
pictures before overhead. The reservation covers retained inputs. Decoder
buffers, encoder working sets and render batches add to peak memory.

### Audited ranking

#### Hypothesis and disproof for successive previews

Keeping the peak error for each displayed picture and each plane should
catch a one-frame colour flash that a shot-wide comparison can miss.
Consider a two-frame shot with two luma errors of 12 in the first frame
and an exact second frame. An upgrade removes both errors and introduces
one Cr error of 10 in the second frame. With a ceiling of 12 the old rule
admits it. Squared loss falls from 288 to 100 and the shot peak also falls.
Reject the upgrade before linking if any Y, Cb or Cr peak rises at the
same display time. A code difference alone cannot establish visibility.

Disprove the guard if the example publishes, if decode reordering compares
different display times, or if a failed upgrade loses the earlier movie.
Compare admitted previews with independent decodes and paused crops on
demo, cards and moving graphics, including 4K within the cache budget.
Exercise titles, footage, heavy effects, alpha, 10-bit and odd geometry
against existing eligibility rules. Reject any expansion of those rules.
Measure missed useful upgrades and wall time too. A strict peak comparison
can discard a visually better encode and can miss errors that move within
one plane. No playback, quality or timing measurements have been made.

#### Calling the audit

Call `frontier::ranked::export_audited_async` with a `frontier::Audit`
after the ranking. If delivery fits, the scheduler goes straight to the
ordinary requested delivery. Otherwise it considers silent CPU H.264
previews with room for a distinct picture at every time. Use the existing
ranker's complete shot partition, semantic exclusions and one concrete
setting per movie. Price verification in the forecast overhead. Set every
loss, including the loss of no movie, in units of summed squared 8-bit
Y, Cb and Cr code differences across all samples in that shot. Each shot
also needs a caller-calibrated maximum absolute code error for any sample.
Zero requires an exact decode. No masking credit is inferred.

After writer drain, reopen the private MP4 and check its single video track,
sample clock, presentation edit, dimensions, colour, planned sync boundaries,
group and total payload bits, and measured encoder time. Decode through flush
in display order. Compare all three planes with the actual inputs, ignoring
stride padding. Require every shot to meet its own loss and peak limits.
Against the previous preview, no shot may worsen in either metric and at
least one must improve in squared error. At each display time the peak in
each plane must also stay level or fall. This adds three bytes of private
history per picture (up to 192 KiB of sample data) across all upgrades.
Use the measured shot losses as the next ranking baseline.
`Publication::observations` holds one record per audited shot. Direct
delivery and ordinary previews have no observations.

A failed audit stops the request before the link. Earlier movies remain
available. Poll cancellation and elapsed time between samples and pictures
and recheck immediately before publication. Blocking decode, file access
and a link already in progress can overrun the budget. An extra scene-cut
IDR can reject an otherwise playable movie. The bundled decoder is one
implementation. Independent playback and visual inspection remain necessary.
A code ceiling cannot establish a just-noticeable difference, prevent all
temporal flicker or detect a misclassified mark. No QP map is applied.

### How this could lose

For two passes costing R + E1 and R + E2 with the same render and pack cost R,
perfect sharing removes at most R. Even free caching cannot reach 2× combined
speedup with positive encode costs. A 10× incremental warm pass requires
R ≥ 9 E2 plus ten times any additional lookup and verification cost. A slow
audit can erase that opportunity. Charge the first preview, every discarded
upgrade and the entire audit. Compare time to first usable movie separately
from time to requested delivery.

| Regime | Prediction to challenge |
| --- | --- |
| Demo and mixed compositions | Nested or external sources fall back. Count refusals. |
| Titles and logos | Protected or unknown shots must never reach ranked compression. |
| Cards and moving shapes | Compare shared and fresh delivery across a one-frame pulse and changed crop. |
| Footage and heavy effects | No reuse credit for unproven inputs. Look for admission overhead. |
| 4K | Contrast one actual held allocation with a moving span that exceeds the cap. |
| Alpha, 10-bit, odd dimensions | Preserve the ordinary format contract. No audited precision conversion or odd-size crop. |

Later, pair cold, ordered, shared and audited runs. Record each scene,
geometric mean and worst regression in elapsed time, memory, bitrate,
first publication and deadline misses. Inject a short decoder tail,
off-grid keyframe, wrong edit, single damaged chroma sample, over-cap
group, cancellation during audit and destination race. Reject any corrupt
publication, missing previous receipt, stale picture, visible degradation
in paused or moving playback, or concealed miss. Disable the performance
claim if total paired costs increase at the same useful quality.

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

The explicit `calibrate_shared_async` variant keeps the first complete
reference set until all three presets have been encoded and decoded. It
requires exactly two movies of input hits in `profile.shared_frames`.
The other trials start their own encoder histories and write separate
private movies. Forecast overhead includes at least the first trial’s wall
time less measured encoding, because the input set dies with calibration.
This floor is an estimate. Compare actual end-to-end calibration time and
peak memory with independent trials. Keep sharing experimental until the
mutation gate passes and a three-output run reaches 1.3× with at most 1.5×
single-export peak memory and no incomplete publications.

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

## Deadline proxies from the CLI

To get a review movie first and spend remaining time on larger versions,
supply a positive integer budget in milliseconds and one to four unique
proxy filenames. All destinations, including the final one, must be unused.
Keep their parent directories present and stable. Relative paths use the
working directory. Give the proxy files the movie container extension.

```sh
effectcraft-cli render main.ecproj --comp Main --out final.mp4 \
  --deadline-ms 30000 --proxy-out quarter.mp4 --proxy-out half.mp4 \
  --proxy-estimate-ms 2000 --delivery-estimate-ms 18000 --json
```

This first attempts a quarter-scale movie, then can go directly to full
resolution if the budget allows. A single proxy path means half scale.
Omitting an estimate removes its meaningful admission floor. The exporter
will still use measured cost for upgrades. The deadline starts at the
exporter's first poll, after project loading and queue setup. It includes
rendering, audio, writer finalization and publication. A slow callback
also spends the budget for the next level. Blocking work can overrun.
Use one strict, unsegmented render with the native writer and continuous
rate control. Queue batches, missing-input exceptions, video helpers,
crop, fixed resize, overflow folders and extra log files are unsupported.

Each completed movie emits `published` followed by JSON on stderr.
`index` is the original zero-based level, even when intermediate levels
are skipped. `proxy`, `halfRate`, rational `fps` as [numerator, denominator],
`frames`, `width`, `height`, `audio`, `bytes`, `path`, `publishedSeconds` and
`onTime` describe that specific file. Progress counts requested delivery
frames only. Drain stderr while processing events.

With `--json`, inspect `deadline.publications` and
`deadline.availableBeforeDeadline` even after an error. The latter is
null if no link returned before the cutoff. A forecast rejection can stop
early with `status` equal to `notAdmitted` and `deadlineMissed` false.
Only `deliveryFulfilled` confirms that the requested movie finished on time.
The CLI exits 1 on a proxy-only outcome. A preflight failure before the
exporter runs can have no deadline receipt.

### Optional half-rate first proxy

Add `--proxy-half-rate` only if missing odd frames is acceptable for
review. The first movie stores original samples 0, 2, 4 and so on at half
the frame rate with the same playback duration. All larger versions keep
the requested rate. The selection must have an even number of frames,
start on the slower grid, end on a frame boundary, and be progressive.
The composition must permit a rate override. The output rate before
halving must be at least 2 fps. The proof compares each retained tick and
the exclusive end on spans up to 65,536 original samples. Invalid requests
fail before publication. The native equivalent is `export_proxy_async`
with `ProxyLadder::half_rate_first` enabled.

There is no interpolation or motion sidecar. A moving card with a known
translation can be shifted to predict a midpoint. A one-frame flash at
that midpoint can have exactly the same sampled endpoints. A player
cannot infer which movie was intended. Keep the original rate to review
cuts, strobing, particle effects, shutter changes and single-frame marks.

With two proxy paths, quarter scale at half rate has about 1/32 of the
original coded pixel samples before rounding. A tenfold first-publication
gain would require fixed work below about 7.1% of the original cost under
a linear model. Neither wall time nor visual quality has been measured.

## Buying a complete movie first

For a native caller that can use a smaller movie, call
`frontier::export_adaptive_async(&[quarter, half], first_estimate, delivery, budget, cancel, notify)`.
Supply one to four unused preview paths, ordered from smallest to largest.
Each step doubles the render scale, ending at the requested delivery. The
example reserves indices 0 and 1 for quarter and half scale on both axes,
then 2 for delivery. The frame clock, span, codec, output channel policy,
audio and render settings apart from scale remain the same. The output
module still applies its usual dimension rounding. A fixed resize, crop,
external encoder or repeated coded dimension invalidates the request.

The first estimate is a positive minimum cost for each preview. Delivery
has its own minimum. Charge planning, callbacks and staging to one budget.
Publish the smallest movie first even when the delivery estimate fits.
Then select the largest remaining size projected to fit. If the first movie
took T through its link at A coded pixel samples, project T × B / A at B
samples. Count width × height × frames for each version. With two completed
movies, use the observed extra time per additional pixel sample
to estimate the next increment. Never credit a negative slope or go below
the larger observed cost of those two movies. A skipped level stays skipped.

This can protect against an optimistic delivery estimate. It can also miss
a delivery that would have fit alone. The first estimate can itself be
wrong, and fixed costs can make the area forecast pessimistic. Render
complexity, codec behavior, storage and thread contention can all change
between passes. A higher resolution does not establish better perceptual
quality. Thin text, grain and small moving marks require particular care.

## Recurring poses and motion blur

The adaptive exporter can retain up to eight distinct pictures in a single
CPU movie of 8 to 1,024 frames at or below native resolution. It considers strict
8-bit RGB jobs with the built-in H.264 or uncompressed MOV encoder and no
disk packet cache. It requires at least three times as many consecutive
runs as distinct poses. The usual path already handles adjacent holds.
Each preview and the requested delivery start with an empty dictionary.
The entire proof runs independently for each movie.

The proof compares every sampled tick against representative ticks from
earlier windows. It includes each active layer's position, opacity and
supported tint control, even for a matte source with its video switch off.
It accepts a limited set of generated artwork and single-level track mattes.
It makes no assumptions about pixel coverage after scaling. Expressions,
footage, adjustments, deep rendering and alpha output stay on the usual path.
A one-frame event still matters at every sampled time.
The explicit half-rate option can omit an event between samples.

For motion blur, the proof accepts up to two visible, unfiltered solids
with constant opacity on timelines of at most 256 output frames. A solid
can have a separately evaluated track matte. A hidden matte source that
itself uses motion blur falls back. The renderer computes the same scaled
source geometry and adaptive placement matrices it would use when drawing.
Every exposure must agree in sample count, order and every matrix bit.
Two frames with the same position and the same shutter endpoints can still
show different motion midway through the exposure. Stop requests and the
time budget are checked between exposure evaluations.

The retention ceiling is 32 MiB, further limited by available memory and
the job cache budget. H.264 keeps its continuous encoder and original
submission order. For uncompressed MOV, a second allocation per pose may
hold its padded RGB packet when both fit. Every original sample still goes
to the writer. Each packet lookup requires the original picture allocation.

The CLI publication field `cycleFrames` counts reused encoder inputs within
this movie. It includes adjacent repeats when the dictionary is active.
It cannot tell how many draws the normal exporter would have skipped.
Compare with a direct export at the same resolution and frame rate.
A larger level may exceed the retention budget or need more distinct poses
because its adaptive shutter samples differ. A fast preview can then make a
pixel-based forecast optimistic. Supply a measured delivery estimate when available.
Neither render speed nor end-to-end speed has been measured.

## Keeping full resolution for held artwork

Call `frontier::export_held_async(offer, delivery, budget, cancel, notify)`
with `HeldPreview { path, min_stride: 10, estimate }` to offer a separate
full-size MOV only if at least ten consecutive original samples can be
represented by each stored sample. Supply an estimate for the most
expensive acceptable preview. Index 0 is the optional movie, index 1 the
unchanged delivery. Both use the ordinary continuous exporter. The first
movie has a lower frame rate and is unsuitable when the consumer requires
the original cadence, even if every change occurs at the same instant.

The original span must align to the source clock, with at most 65,536
output times. Consider strides from the requested minimum through 64,
keeping at least one stored picture per second. Require an integer number
of strides before and within the selected interval. Classify every original
picture in batches of 64 using the existing generated-art equality proof.
Carry the previous index into each batch. A changed class at index i rules
out every stride that does not divide i. Select the largest remaining stride
whose slower rate preserves each retained tick, sample count ratio and
exclusive end. A pulse inside a proposed hold invalidates it even when both
ends match. No packet is repeated or taken from another movie.

The proof is restricted to native-size CPU RGB at 8-bit render depth,
without external inputs, attached caches, expression host or accelerator.
Only uncompressed MOV and ProRes are considered. An ineligible job, an
unproved hold or an initial preview estimate above budget skips the offer
and tries the original job under the remaining budget. A failed export
stops the request. The proof checks the render inputs. It cannot certify
independent players, the compressed picture or audio decoding.

## Handoff and disproof

Consume `Event::Published` immediately. After the run, use
`outcome.available_before(budget)` for the last link known to have finished
strictly before the deadline. `frontier()` also includes a late link.
Only `delivery_fulfilled()` confirms the requested delivery on time.
Publication is cooperative. No complete movie is guaranteed for an
arbitrary budget. Keep public files stable until consumers finish.

Neither method has measured speed or quality results. At quarter scale a
16-fold reduction in pixel count can yield a 10× first-movie gain only if
unscaled work takes at most 4% of the original time in a linear model. A
stride of 15 removes 14 of every 15 raw picture payloads. An exporter that
already draws held frames once may save mostly storage traffic. Count both
passes and earlier proof time when comparing time to final delivery.
Pair direct and deadline exports on the same machine. Record misses,
bytes, peak memory, first usable movie and delivery time separately.
Reject on any wrong sample, altered transition time, missing audio or
alpha, lost previous movie, overwrite or false delivery. Read the last
frame and seek across every transition using an independent decoder.
