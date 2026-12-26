# HEVC search and held input advice

Status is source only. No build, patch application, timing, bitrate or
independent decode result exists for this experiment. The native opt-in is
`EFFECTCRAFT_ENCODER_PRIORS=1`. Keep it off by default.

For the separate stock HEVC experiment, see [replaying a stable P picture](hevc-stills.md).
It has its own switch and requires no codec patch.

## Two different savings

* **Stock HEVC and AV1, shared 8-bit GOP input.** The renderer sometimes
  supplies the same immutable `Held420` allocation again. The encoder's
  scratch already contains the widened samples. Compare a weak handle to
  the actual frame allocation, after the ordinary depth check and a check
  of the advice index and size. Weak ownership prevents address recycling
  and lets all three sample vectors die. Every unrelated write replaces or
  clears the handle. A hit avoids reading and widening the samples. Every
  packet still goes through normal encoding or the existing independent
  replay policy. No deep samples, inferred holds or equality hashes qualify.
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
