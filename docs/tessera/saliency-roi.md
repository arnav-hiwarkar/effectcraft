# Text and artwork protection for HEVC search

**Experimental, off by default.** Regional QP writes failed the quality screen
below. The export path uses protection as a search constraint only. It cannot
request a different slice QP, spend the [JND budget](jnd.md), skip a residual
or authorize reuse. There is no measured export speedup.

## Use and limits

For native software HEVC, set both `EFFECTCRAFT_ENCODER_PRIORS=1` and
`EFFECTCRAFT_SALIENCY_ROI=1`. The [hint oracle](hint-oracle.md) retains priority.
Only when the linked codec advertises render hints, the oracle has no
analytic regions and the index is positive does the producer ask for a map. Held and direct 4:2:0 input and shared deep HEVC planes
can supply evidence. The debug target `effectcraft_export` reports the count
offered and `regional_qp_applied=false`. Stock HEVC declines search. With the
optional oracle patch, the encoder checks the actual filtered reference and
predictors, including both chroma planes. Count verified hits separately.

For offline analysis, create `effectcraft_export::cert::saliency::Plan::new(&job)`
once. Call `propose(key, &picture)` for each actual input, where `key` is a
`jnd::FrameKey` in output coordinates. Read `map.deltas(key)` at the matching
display sample. The API checks dimensions, sample range, depth and plane
storage. The caller must associate the picture with the right job and time.
This borrowed path always rebuilds the map. A refusal produces no map.
An all-zero map requests no protection.

During export the plan can keep one grid and a weak reference to the shared
input. Each submission checks the sample and recomputes visible bounds in
layer order, including across cuts and out-of-order requests. Only the same
picture allocation with identical coverage can reuse the grid. A hit binds
the grid to the current display key and rebuilds the sparse search regions.
Contention falls back to fresh analysis. The cache keeps no pixels alive.

* Use the generated-canvas checks for at most sixteen independent layers.
  Measure fixed local content once using the renderer. Plain bundled text
  up to 1024 bytes, fixed supported shapes and solids can move, rotate and
  fade. Sample the output clock and layer-time transform at each picture.
  Map all four corners and grow by one pixel before clipping. These are
  saliency estimates. Strokes, whitespace and occlusion can bias them.
* Mark intersecting 16×16 cells in raster order. The most protective request
  wins, −2 for text and −1 for other artwork. Never increase background QP.
  Keep a request only when Y, Cb or Cr spans at least 12 eight-bit code
  steps within the cell plus one sample on each side. Scale the threshold
  for low-aligned ten-bit planes. Contrast can belong to another layer.
* Offer up to twenty rectangles, text first. Extend a horizontal run
  vertically only when the very next row has the same span and priority.
  Existing rectangles can grow at capacity, including into a clipped bottom
  row. A neutral cell, a split or a priority change breaks the run. The search adapter converts either negative value to the existing
  −1 protection constraint and suggests zero motion. A proposal is useful
  only when the live predictor agrees. The oracle still checks lane adjacency,
  display index, size and key interval. IDRs, replay gaps and changed chroma
  cannot use an unverified prediction.

## Attempt to disprove regional QP use

An independent synthetic screen used FFmpeg 9.1 with libx264, 24 frames of
256×144 8-bit I420 at 24 fps, medium preset, one thread, AQ mode 1, key
period 24 and scene cuts disabled. Both arms used CRF 43, 38, 33, 28, 23
and 18. The candidate alone used `addroi=x=64:y=48:w=64:h=32:qoffset=-2/51`
over high-contrast block lettering. Measure elementary stream bytes and
pooled decoded Y PSNR, globally and on that crop. Integrate PCHIP log bytes
over each pair's shared PSNR interval. Positive BD-rate loses.

| Synthetic regime | Whole frame | Lettering crop |
| --- | ---: | ---: |
| Title over moving gradient | −4.25% | −13.92% |
| Flat animated cards | **+0.85%** | −1.08% |
| Moving texture | −2.80% | −14.78% |

The cards regression vetoes general QP activation even though the crop
improves on average. At CRF 28 the candidate also used 2487 versus 2340
bytes with slightly worse whole-frame and crop PSNR. A denser cards sweep
at every integer CRF from 18 to 43 was nonmonotonic. No second BD estimate
was accepted. This is an external fixed-rectangle policy challenge. It does
not measure this Rust map, HEVC, the real project corpus or wall time.

## Remaining controls

Use paired exports with the same reference and codec build. Require exact
packet, reference, seek and timing parity for the search path. Count map cost
and discarded proposals. Static titles and returning cards may already hit
the existing oracle or replay. Moving text is the fallback target. Mixed
demo, footage, precomps, heavy effects, shutter samples and alpha are refusal
controls. Test 4K for scan overhead and Main10 for low bits and chroma-only
edits. HEVC crop or padding on odd sizes declines the plan. Partial cells
on valid dimensions are clipped. No cold-export or 10× inference follows.
