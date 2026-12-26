# Optional movie input priors

The [HEVC search and held input experiment](hint-oracle.md) extends this
original design. It adds a guarded codec delta, verified shared-plane reuse
for HEVC and AV1, and a sparse search plane. The original ProRes scope and
kill criteria below describe the first experiment.

## Hypothesis

A small, frame-local hint plane can carry source information to a movie encoder
without retaining a picture or changing the codec's decisions. The first
experiment targets 8-bit RGBA going to ProRes. Flat backgrounds and letterboxes
can repeat the first scanline even on a frame with moving graphics. Predict a
repeated band from a cheap probe, verify whole rows on the final input, convert
one representative row with the existing converter and copy its Y, Cb and Cr
to the matches. The converter uses horizontal chroma sampling and no vertical
filter. Keep alpha conversion and the complete independent encode live.

Separately, a single generated 2D solid with position as its only animation
can supply a sparse region, a backward motion candidate, a stillness estimate,
a small quantizer bias and a possible cut on activation changes. Bind these to
the actual output index and the preceding display sample. Decline unknown
transforms. These predictions have no authority over references, search, QP,
keyframes, packet reuse, scheduling or timestamps.

## Counterexample

In a 72 by 8 HEVC picture, an unchanged final block with source luma 144 can
have a zero-motion prediction of 128. A changed left neighbour introduces a
merge vector pointing eight pixels left at 144. Retaining the old skip loses
16 levels even with no reference drift. Equal source also cannot certify
reconstruction after deblocking, an adaptive transform choice at a new QP,
or the reference actually used for a reordered frame. A syntax-only replay
can omit prediction state installed by search.

Even in the narrower conversion experiment, identical row prefixes can hide
a one-byte change at the far edge. Equal luma can hide different chroma.
Compare every RGBA byte of each reused row at the same width in this frame.
A missed or stale prediction must cost at most extra work. No prior picture,
damage rectangle, layer position or hash establishes equality.

## Kill criteria set before implementation

* Reject any difference from disabled output in converted planes, alpha,
  packet bytes, count, sync flags, PTS/DTS, flush, audio or independent decode.
  Challenge odd widths, one-row images, a last-byte edit, false hints, cuts,
  reordered frames, repeated runs, cache gaps and unsupported transforms.
* Reject any missed cancellation or publication error, unbounded hint
  storage, extra source reads or reuse across incompatible input layouts.
* Require observed conversion savings on changing graphics after existing
  hold reuse. Compare at least five alternating cold pairs on the same runner,
  including producer and verification time through final write and peak RSS.
  Drop promotion if target wall time fails to improve or any dense control
  regresses by more than 1%. Report per-scene results and worst regression.
* Keep general search changes on hold pending an independent exact-decision
  oracle reaching 1.3× representative geometric mean. Historical still and
  hold timings do not measure that ceiling. This experiment supplies no
  codec search speed, quality, or whole-export result.

## Implementation boundary

Set `EFFECTCRAFT_ENCODER_PRIORS=1` for a native job. The default path calls
`VideoEncoder::encode` directly. The opt-in path supplies a borrowed
`Option<&Priors>` to `encode_with_priors` for fresh submissions through
`movie`, including serial MP4, parallel GOP lanes, MOV windows and misses in
the independent packet slot. A MOV run uses its first actual display index,
including after a carried hold. Replay and repeated packets need no new input.
WebM has a separate caller and stays outside the experiment.

The producer uses constant storage per submission. Its analytic model accepts
one plain square-pixel solid at full output scale, progressive sampling and
identity scale/rotation with fixed anchor and opacity. It reads Position in
layer time at output indices i and i−1, independently of worker order. It
rejects fields, crop, resize, expressions, effects, masks, parents, mattes,
3D, motion blur, frame blending and other unsupported transforms. A missing
model leaves only the independent packed-input probe available.

* The source record identifies the layer and its clipped geometric bounds.
  Confidence distinguishes analytic placement from a sampled row prediction.
  Neither establishes a match with a reconstructed reference.
* An activation change suggests a cut. Equal positions suggest stillness.
  Motion uses previous minus current in quarter pixels, positive right and
  down. Reject displacements beyond 64 pixels on either axis or off the
  quarter-pixel grid. Rounding can manufacture an aligned chroma candidate. The first picture has no transition.
  A visible solid gets a proposed −1 QP bias as an experimental policy.
* Only the ProRes RGBA8 adapter consumes a prediction. The probe compares
  up to 64 bytes of row zero against row one or the final row. On a matching
  index and size the adapter verifies the complete matching prefix and
  suffix against row zero. It converts the last prefix row and all intervening
  rows, then copies that representative into the verified rows. A fully
  matching frame still converts one row. No deep-input shortcut applies.
* Trace logging under `effectcraft_export` reports generated source advice.
  Debug logging reports verified and converted rows on ProRes hits. No
  provider consumes motion, stillness, cut or QP suggestions. A future
  consumer would need to bind evidence to its actual reference, layout and
  live codec state, including through any reorder queue.

## Next falsifier

Compare a moving graphic between equal bands with a version changing just
the final blue or alpha byte in the last row. Include a fully repeated frame,
a false prefix match with no equal rows and a one-row residual. Compare
4:2:2 and 4:4:4 planes and packets against ordinary conversion first.
Then vary the display cadence, worker cap and cached spans and inspect the
indices around a collapsed run. The implementation is unbuilt and unmeasured.
