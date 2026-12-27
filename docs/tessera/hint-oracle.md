# HEVC search and held input advice

Status is source only. No build, patch application, timing, bitrate or
independent decode result exists for this experiment. The native opt-in is
`EFFECTCRAFT_ENCODER_PRIORS=1`. Keep it off by default.

For the separate stock HEVC experiment, see [replaying a stable P picture](hevc-stills.md).
It has its own switch and requires no codec patch.

## Where advice can save work

* **Stock HEVC and AV1, shared 8-bit GOP input.** The renderer sometimes
  supplies the same immutable `Held420` allocation again. The encoder's
  scratch already contains the widened samples. Compare a weak handle to
  the actual frame allocation, after the ordinary depth check and a check
  of the advice index and size. Weak ownership prevents address recycling
  and lets all three sample vectors die. Every unrelated write replaces or
  clears the handle. A hit avoids reading and widening the samples. Every
  packet still goes through normal encoding or the existing independent
  replay policy. No deep samples, inferred holds or equality hashes qualify.
* **Stock HEVC, generated stills.** A [still interval](#stock-hevc-still-inputs-on-generated-timelines)
  lets the adapter try an exact comparison even on a fresh allocation.
  Serial inputs can also keep a weak binding to the widened planes.
* **HEVC with the experimental codec delta.** The dependency pin is unchanged.
  The fork carries [the wavefront baseline](../../patches/craft-libs-all.patch)
  for revision `a754ce614e68eaa6f767c8ede383085666f89264`. The separate
  [render hint delta](../../patches/hevc-render-hints.patch) targets that
  baseline after application, outside the application checkout. It does
  not target the still or decision replay labs. Resolve the application
  against that combined codec for a search trial. Record the resolved source
  and both patches in the measurement receipt. The encoder's inherent
  `encode_with_render_hints` takes precedence over the stock extension trait.
  The matching patch advertises `RENDER_HINTS`. Stock and older builds
  without the flag decline at job setup, before the pair walk or saliency
  scan. Empty advice and prefix repair select ordinary encoding explicitly.
  Held-plane reuse and source metadata remain independent of that flag.

The debug log target is `effectcraft_export`. A widened-plane reuse log
indicates input work avoided. `verified_searches` counts motion searches
bypassed, including trials later discarded by mode selection. It excludes
merge-only shortcuts. Zero is a valid count. A decline has no hit count.

## Why a wrong hint must lose

The sparse plane has at most 16 foreground rectangles and four stationary
bands. Single-solid movement uses the renderer timeline's display sample
pair. Whole chroma displacement must map both edges back to the old
footprint. The exclusion covers both old and new positions. For a stack,
reuse the CPU certifier's damage union and demand exact source support at
both ends of each moving rectangle. A whole-picture hold may also come
from matching slots within a single two-sample ExactBatch walk. No input
picture, trace or block map is kept for the search experiment.

Reject mismatched geometry, a mismatched display index, a missing or
nonconsecutive fresh predecessor on this lane, or a key interval boundary.
A replay hit clears continuity. The codec independently excludes IDRs. It
consumes advice only for one encode call and removes it even on error.
The single-reference P picture supplies the filtered reference. The source
row is local to a wavefront worker but the reference uses full picture Y.

1. The first live merge vector must equal the proposed vector. The whole
   coding unit must fit inside the proposed region and the translated
   visible picture. Require integer luma displacement inside the search
   range and equality of **every** predicted luma word. A requested −1 QP
   gets stricter verification, requiring whole chroma displacement and
   exact Cb and Cr too. Invalid protection values decline the plane.
   This codec has a slice quantizer. It applies **no regional QP change**.
   For neutral background, ordinary chroma mode and residual work remains
   essential even with a perfect luma match.
2. The first merge candidate has zero luma SATD and the smallest index
   charge. Equal costs retain the first. The ordinary skip and merge mode
   trials still run. For motion search an exact predictor can reach the
   minimum vector charge and zero SAD and SATD. Zero motion is tried first.
   Accept zero only when predicted. For motion require the first AMVP
   predictor to match and neither predictor to be zero. Otherwise retain
   ordinary motion search. On a proven hit the vector equals the selected
   merge vector, so the encoder emits no separate MVP choice.
3. Keep residuals, intra competition, splits, CABAC, reconstruction,
   deblocking, rate feedback, packet order and all cache keys unchanged.
   This reasoning depends on the exact baseline cost function, candidate
   order and single reference. Re-derive it before any codec revision.

A counterexample to a weaker rule is a flat moving graphic where both zero
and the proposed nonzero AMVP vector have zero error and minimum bit cost.
Picking motion loses the tie and can change subsequent predictors. Another
is an unchanged source after lossy reconstruction. Comparing successive
source pictures alone cannot prove the reference match.

## Corpus expectations and rejection

| Regime | Expected opportunity or negative control |
| --- | --- |
| Demo, layered mixed content | Unsupported layers veto the analytic walk. Count the full refusal cost. |
| Title and cards | Shared GOP holds can save widening. Fixed poses need a supported equality walk. Thin edges and changing antialiasing reduce matches. |
| Moving solid | Stationary bands outside both footprints are the main candidate. A two-pixel step may qualify inside. A one-pixel step cannot qualify inside with protected chroma. |
| Footage and heavy effects | Expect refusals and little gain. Measure the added walk and rate debt on noisy cuts. |
| 4K | More words per verified hold, more verification traffic and wavefront contention. Include peak memory and drain. |
| Alpha | No alpha shortcut. Compare VP9 alpha, ProRes alpha and matte-only control streams independently. |
| Main10 | No widening reuse. Test all ten bits of the actual filtered reference, including a one-code change in V. |
| Odd dimensions | Refuse the search plane on a crop or pad that changes the geometry. Challenge clipped visible edges and coded padding separately. |

Later compare the **same** instrumented build with advice disabled and
enabled. Also run the stock pin and a deliberate refusal. Alternate at
least five cold pairs per scene at four or more overlapping quality points.
Record actual payload bytes, Y/U/V quality and BD-rate, packet and filtered
reference equality, independent decode and seek, audio, sync flags,
timestamps, flush, peak RSS and whole-export wall time. Include late cache
misses, lane gaps, a false still, occlusion, low-bit chroma edits, mismatched
allocations and cancellation. Report per-scene medians, geometric mean and
worst regression, with all preparation and misses included.

Kill on any unverified shortcut, packet or reconstruction drift, worse
BD-rate on any scene, changed failure handling or publication. Hold promotion
without a broad wall-time improvement and reject a dense regression over 1%.
The existing search promotion threshold is 1.3× broad encode geometric mean.
A tenfold wall-time win would require removing at least 90% of baseline
time even with zero guard cost. These paths retain rendering and most codec
work. There is no evidence for that regime here.

See [text and artwork protection](saliency-roi.md) for the optional contrast-checked fallback when the analytic search plane is empty.

## Segment features for encoder forecasts

Call `effectcraft_export::content::Timeline::compile(job)` once for the same
immutable job used to build the shot layout. This public query works without
an encoder, an environment switch or access to the source pictures. Keep the
ordinary predictor if it returns `None`. Discard the result after edits,
clock changes or changes to render overrides.

```rust
use effectcraft_export::content::{Class, Timeline};

let timeline = Timeline::compile(job)?;
for shot in layout.shots() {
    let coverage = timeline.coverage(shot.frames.clone())?;
    let captions = coverage.frames_with(Class::Text);
    let plates = coverage.frames_with(Class::Footage);
    let gradients = coverage.frames_with(Class::Gradient);
    let grain = coverage.frames_with(Class::Noise);
    let graphics = coverage.frames_with(Class::Flat);
    let uncertain = coverage.frames_with(Class::Unknown);
    // Use the six counts as features alongside measured per-GOP observations.
}
```

Each count is in output pictures. A caption over a plate counts toward both
classes. Two overlapping captions count once. To find simultaneous classes,
iterate `timeline.segments()` or call `timeline.at(index)`. Segments use
half-open picture ranges. They coalesce even when the source changes if the
set of classes stays the same. They cannot establish cuts, holds, reference
identity, perceptual floors or permission to change a quantizer.

The walk follows active video layers, solo, guides, enabled effects, proxies,
nested trims and unit-speed precomps. The export clock maps each boundary
by binary search, separately for the two field streams including pulldown.
An event sweep tracks how many contributors remain in each class. Storage
depends on graph size. Traversal stops beyond 4,096 expanded layers, 65,536
inspected child entries, precomp depth 16 or shape depth 32. Cancellation,
overflow, exhausted limits and audio-only jobs return no timeline.

A flat label includes an empty canvas or ordinary vector work. Gradients
include gradient fills, strokes, overlays and known ramp generators. Noise
covers known procedural generators. Imported stills and sequences count as
footage. Retimed precomps, matte dependencies, unfamiliar effects and 3D
contributors can produce Unknown. The model does not evaluate occlusion,
opacity, expressions, off-screen geometry or shutter support. A logo drawn
as a path is still a graphic. Keep semantic assessments independent.

With native encoder priors enabled, debug logging on `effectcraft_export`
emits `prior content` records with start, exclusive end and class set for
each run. Capture these separately from timing trials. VP9 alpha probes
alternating RGBA row pairs near the centre for screen graphics and adjacent
pairs for other classes. Full byte verification precedes reuse. The optional
HEVC search extension avoids repeatedly validating the stack when a segment
contains footage or generated noise. This veto depends on the present
whole-stack restrictions of both analytic walkers. Revisit it if either
learns to handle those inputs. The normal encode path stays available.

No speed or quality result has been measured for these changes. Compare
classification plus all range queries against a per-sample graph walk.
Measure full export separately, including startup and the cost of declined
probes. For VP9 compare converted planes and decoded alpha, including an
odd-width final pixel differing outside the sampled window. For HEVC compare
search proposals and packets with and without the veto on mixed stacks.

## Stock HEVC still inputs on generated timelines

Hypothesis recorded before implementation against `457d853f9`. On titles and
cards the same picture can arrive as serial YUV or as a fresh allocation,
even when the codec lacks a search API. Restricting a comparison with the
lane's widened input to pairs inside one certified still interval could
avoid repeated stores, especially at 4K. A bound immutable owner could also
avoid the comparison on longer runs. This is an input preparation experiment
under `EFFECTCRAFT_ENCODER_PRIORS=1`. It gives no permission to reuse a
reference or packet, skip a submission or change QP.

Try to disprove it with a one-code edit in the last Cr sample inside a
predicted hold, a restored older allocation, a card boundary, a lane gap,
an IDR and a global adjustment. Require exact input and packet parity with
ordinary encoding. Moving graphics, mixed demos, footage and heavy effects
are refusal or overhead controls. Exclude alpha, Main10 and odd geometry.
Kill on a wrong accepted hint, any worse scene BD-rate or the wall-time
regressions above. Count all comparisons and misses. No result is measured.

The producer uses the existing generated-artwork proof for up to 64
independent layers. The next trim or transform key ends the interval.
Adjustment layers, moving segments, unsupported filters and staged timelines
decline. The adapter requires the right picture index, dimensions, a fresh
adjacent predecessor and a non-key position. It compares against input
scratch only. A mismatch widens the entire picture and replaces the weak
binding. The separate fixed-reference path already checks repacked inputs
when there is no group cache, so it gets no second scan.

Count the debug messages `HEVC still prior reused bound input`,
`HEVC still prior matched all widened input samples` and
`HEVC still prior declined=input-mismatch` separately. A hit says nothing
about motion search, rate control or reconstructed pixels.
