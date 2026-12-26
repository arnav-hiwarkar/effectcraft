# Exact 4:2:0 tiles for translated solid layers

## Hypothesis and scope

At b3ea0f47c, movie damage joins footprints into a box. The optional prior
probe can recover clean tiles after drawing RGBA. M5 can share returning
whole byte pictures. A different opportunity exists before the first draw.
A stack of flat rectangles can have millions of pixels but very few distinct
2×2 cells. Compositing and packing one cell per region could save work on a
cold CPU export, including deep Main10. No build, parity, quality or speed
result is available.

Native jobs try this path automatically for generated stacks. An
unconnected, unproxied audio-only layer is permitted. It supplies no
picture and its audio remains on the original timeline. Set
`EFFECTCRAFT_TESSERA_TILES=0` or `EFFECTCRAFT_TESSERA=0` to opt out.
The individual setting wins. It applies to individual movie batches
and independent GOP passes.
The existing exact GOP experiment gets first refusal if both are on.
One unproven sample declines the tile batch. The ordinary export paths
remain available. There is no driver skip, packet replay or change to
submission order, audio or timestamps.

## Why a tile can be held

1. Validate *every* layer, even outside its trims, in an immutable
   CPU job. Require unmanaged native RGB, an even coded aperture at
   native scale, progressive samples, unit-scale solids, whole
   translations and finite unit colours. Require Normal blending except
   for isolated Screen described below. Validate
   keyed position and opacity. Exclude dependencies such as parents, masks,
   neighbourhood effects, fields, shutter reads, expressions, proxies and external
   picture sources. Since this leaves no fallible footage read, strict footage can be
   off. A queue may have an accelerator attached if it settled on CPU.
   The encoder hook can remain attached even on software retry.
   The proof detaches layer caches and the expression host. A retained export
   still records the pass's file reads for each picture. Limit to 16 layers,
   256 keys per animated property and 64 requests plus a possible movie
   predecessor.
2. Evaluate each requested time. Translate both ends of each footprint
   before clipping. For each edge e insert floor(e/2) and ceil(e/2) in
   chroma coordinates. Include both pictures' edges and the canvas ends.
   Within a resulting rectangle, every cell has the same layer memberships
   at each of its four pixel positions, separately for each picture. Odd
   edges isolate a mixed cell. Omitting the old cuts could leave an entire
   vacated rectangle undetected. One fully visible solid may carry a
   standalone linear ramp. Require a strictly horizontal or vertical axis
   and zero scatter at every active sample. Evaluate the real effect across
   the entire varying source dimension, up to 8,192 pixels, and cut at
   every chroma cell along that axis in both poses. Keep each value through
   the selected depth. Even two endpoints that round to the same RGB byte
   can land on different native ten-bit luma codes. Radial and oblique
   gradients, clipped ramps and any scatter decline this path.
3. On the compact image, quantize the authored solid to the resolved render
   depth. For an enabled, flat stack of up to eight unconditional pointwise
   effects, run the actual CPU stack once on that solid pixel at the requested
   time. Each step reads only that input pixel, its bounded numeric or boolean
   parameters and frame context. By induction every position in the solid has
   the same result, including rounding after every effect. A full-size solid
   already covers its domain, so the representative needs no buffer growth.
   Reject a final pixel outside finite opaque unit RGBA. A parameter change
   alone can invalidate a tile even if all footprints stay fixed.
   For ordinary cards, multiply by layer opacity before Normal blending.
   For track mattes, resolve all links before sampling. Require a different
   solid with no matte or Preserve Transparency of its own. Include both
   poses of the matte in the grid, even with its video switch off. Only
   visible cards contribute independently to the backdrop. A missing
   reference declines the job. An inactive, transparent or out-of-bounds
   matte sample supplies transparent black, which still admits the fill
   for an inverted matte. Use the renderer's alpha or luminance operation
   on that sample including matte opacity. Next apply Preserve Transparency
   using the current backdrop alpha if requested, then the fill opacity.
   Perform the same isolated Normal or Screen blend as the renderer.
   Screen reads the backdrop even at full coverage. At each step the
   backdrop has identical values per cell phase by induction, so neither
   dependency needs a full image. Round after each layer at render depth.
   Composite the background through the negotiated packer. A byte project keeps its normal RGBA8 conversion even
   for ten-bit delivery. A 16 or 32 bpc project stays in float through the
   native Main10 packer.
4. For a deep render going through byte RGB, evaluate the actual dither
   rounding at both noise endpoints after background compositing. Rounding
   is monotone in the noise, so matching endpoints prove every possible
   coordinate yields the same byte. If even one of the four phases can
   vary, subdivide both axes of that rectangle into individual chroma cells.
   Check both pictures. A disappearing card can leave noise behind even
   when its first cell matches the background. Apply the real threshold at
   the original canvas coordinates, then run the negotiated YUV converter.
   Decline the batch if the refined grid exceeds either 16,641 cells or a
   quarter of the canvas cells. Long crossing strips can hit this cap.
5. Start with a full expansion. For a later picture, the previous cell at
   the tile origin represents every previous cell there by steps 2–4. Compare
   all four Y values and both chroma codes at full precision. Equal codes
   across the grid keep the previous allocation. For a full-width grid
   with only one row of chroma cells, compare the entire packed row pair.
   On a miss with a shared predecessor, expand the current representatives
   directly into new planes. Each horizontal interval repeats a pair of Y
   codes per luma row and a single code per chroma plane. Copy the complete
   two-row Y pattern and single-row U and V patterns within each band until
   its last row, including any partial final doubling. This avoids cloning
   the previous planes before overwriting the changed rectangles.
   An exclusively owned movie tail can instead supply the backing vectors
   for an in-place patch of changed rectangles. Consume both the picture
   and any nested HEVC plane owner. A surviving strong alias at either level
   requires new buffers. Publish changed pictures with fresh identities so
   weak encoder references cannot see a different frame. Keep contiguous
   expansion when every column is distinct. Equal ordered card lists can
   skip the compact draw entirely. Even when distinct sources
   round to the same output, the next partition uses the latest geometry.
6. A movie tail must come from this path, job, conversion, size and immediately
   preceding index. GOP passes have no tail. They evaluate the actual requested
   indices in scheduler order. Sharing an allocation never removes a sample.
   For recurring pictures look back at most 16 requests in the batch.
   Compare the complete ordered pose including opacity, hidden providers,
   preserve flags and evaluated strip data. Pin an incoming tail across
   a change only when its pose returns later in this batch. The next
   partition always uses the current pose. GOP conversion removes
   duplicate owners before moving each plane allocation once, then
   expands the slot list in scheduler order. No new history survives
   beyond the existing one-picture movie tail.

## CPU pictures for a hardware encoder

The movie writer asks the encoder for its input before dispatching a
batch. An attached hardware encoder can request planar samples, NV12 or
P010. The sequential movie path uses the same CPU retry layout for a
GPU lease request when the CPU has already been chosen. The tile proof
cannot settle Auto, replace a GPU draw, or create a GPU mapping.

Use the ordinary surface packer on the small picture. Keep byte-derived
P010 separate from deep P010. For deep NV12, perform the dither proof
above and feed the byte converter RGB rounded at the delivered picture
coordinates. Preserve the original deep surface tag on the result.
Each 2×2 cell contributes three pairs in storage order across the two
planes. Compare both Y pairs and the interleaved UV pair at their own
offsets. Copy whole pairs to preserve all bits of each little-endian
word. An exclusive tail can be patched after retiring its identity.
Otherwise expand Y and UV into a single owned allocation and submit it
through the normal encoder. A 4K P010 surface remains 24,883,200 bytes.
A backend retaining the last input for comparison may prevent recycling.

## Repairing shutter motion on the ordinary CPU path

When tiles decline a shutter, the existing CPU damage planner can still
repair a fixed plain solid with a hidden solid matte. This path is also
available independently of the tile switch. The shared export caller
requires an 8 bpc render and an output that permits partial packing.
The fill must remain visible across both samples. Both solids must be
independent, with no parents, masks, styles, effects or expressions.
The fill must have no animation or stencil blend. The matte can
move, fade or leave its trim. Float projects keep the previous rules.

At each active time, resolve the matte's actual solid dimensions and scale
and ask the compositor for all its placement matrices. Equal opacity and
bit-identical ordered shutters keep the same matte. Otherwise join their
padded landings at both times. Outside this union both matte samples are
transparent black, giving equal coverage even under inversion. Backdrop
changes contribute their own damage. Intersect the matte damage with
the fixed fill's landing, then grow the result to chroma boundaries
and keep the existing area cutoff. A moving fill cannot use this argument,
since inversion exposes it outside the matte.

A clipped shutter retains its full sample count and original sampling
origin. Preserve Transparency still checks backdrop alpha across the
entire requested region. The repair tests move the matte away and back
between frame centres, cross a trim in reverse, and compare a reassembled
frame with a whole draw. A separate narrow clip cuts through a shutter
and checks both the inside pixels and untouched exterior. Full source
buffers and copying unchanged output may still dominate wall time.

## Repairing pointwise adjustments on the ordinary CPU path

An unmasked adjustment solid translated by whole output pixels has unit
coverage inside its rectangle. Compute the two ends of each axis before
clamping to the canvas. For an independent pointwise adjustment, intersect
this rectangle with the requested repair and use the ordinary band
compositor there. Neither the white source buffer nor a coverage image
is needed. Full coverage still permits the existing shared grade run.
Masks, track mattes, fractional placement, shutter motion and effects
that read neighbouring pixels keep their existing paths.

After the dependency walk, a changed eligible adjustment contributes its
old and new rectangles to the frame's damage. The old rectangle also
repairs a layer leaving its trim. A fixed footprint still needs repair
when the grade changes. Changes below the adjustment contribute separately.
The existing chroma alignment and area cutoff apply to the union.

The packed repair test uses a second scene with a full white track matte
to force the coverage renderer. It checks a partly offscreen origin,
odd edges, motion, a grade change, Normal and Screen blends, and trim
crossings in both directions. A fractional previous position or a spatial
effect must keep the conservative decision. This work does not remove
all canvas storage or encoder input copies.

## Expected tile regimes, unmeasured

| Scene | Expected behavior and principal risk |
|---|---|
| Demo and text titles | Decline text, shapes and nested comps. Eligibility still costs time. |
| Cards | Best candidate for translated solids and fades. Shape cards, rounded masks or shadows decline. No assumption that a named benchmark qualifies. |
| Moving | Separate old and new edges handle large jumps and partly clipped slides. Fractional placement or a source beyond the admitted bounds declines. |
| Footage and heavy effects | Decline media, spatial and temporal dependencies. Flat pointwise grades on solids can qualify. |
| 4K | Fewer colour calculations can matter. A shared predecessor requires a full write on a change. An owned movie tail can keep clean cells in place. |
| Mattes | One-level solid alpha and luma mattes, inversions and Preserve Transparency can qualify. Motion blur, chained mattes, Dissolve and adjustment layers decline. |
| Alpha | Layer opacity participates in the RGB composite. Alpha and RGBA outputs retain their existing routes. |
| 10-bit | Native Main10 and byte-derived Ten take separate paths. One changed low bit must survive. |
| Odd | Odd layer edges are represented explicitly. An opted-in crop can have an odd origin and lose a trailing row or column to codec fit. Odd coded sizes, padding and uncropped size mismatches decline. |

Before adding ramp or dither cuts, 16 layers across two poses give at most
129 intervals per axis. Cap the product at 16,641 cells before drawing the
compact image, including when a ramp changes direction. A 3840×2160
horizontal ramp on its own takes 1,920 cells for native Main10. Retaining
65 strips of 8,192 float RGBA samples would cost about 8.1 MiB.
At 3840×2160 the grid uses at most 16,641 converted cells out of 2,073,600,
or less than 1% of the original cell count. This arithmetic excludes the
layer walk, memory traffic and encoding. It is **not a throughput estimate**.
Dither refinement can change the aspect ratio and adds up to two extra
compact draws. Each float image stays within 66,564 pixels. A changed 4K
Main10 picture still costs 24,883,200 bytes of plane storage. For a full
fade with a shared predecessor, the old clone wrote 24,883,200 bytes
before the dirty fill wrote another 24,883,200. Direct expansion writes
24,883,200 bytes of plane payload. This counts logical writes only.
Repeating rows may lose to copying a mostly unchanged picture on fragmented
grids. A uniquely
owned tail can save that write on clean tiles only at a batch boundary.
Serial expansion can lose to parallel full draws on tiny or dense scenes.

## How to disprove it

The added tests compare against uncached full draws, including an occluded
fade, a sub-byte pulse in the last pixel, sliding edges, chroma-only changes,
reordered requests and carry across a batch boundary. They also exercise
refusals, job or converter changes, and animated grades inside a stack at
multiple render depths. A dim card cut to black checks the previous dither
pattern and odd-edge movement across three byte-based converters. The
shallow ramp case checks a single-byte plateau against varying Main10 luma
through motion, a direction change and cuts. A full-canvas version must
decline dense byte dither even when native rows can repeat. Uneven band
heights and a bottom-right-only change challenge row repetition. Consecutive
movie batches exercise weak picture observers and a live inner HEVC owner.
Moving matte tests compare cuts in both orders at three render depths.
An opaque fill over a translucent backdrop challenges Screen, and missing,
cyclic and chained links must decline even outside the matte trim.
These tests do not time a complete export.

For a later paired comparison, use `RUST_LOG=effectcraft_export=debug`
to identify admitted batches. The `tiles420` line reports requested frames,
held allocations, total canvas cells and converted representatives. Trace
adds written cells and whether a changed picture recycled plane storage.
Measure with logging off. Compare with the same fork head and flag off,
and independently with full uncached draws. Include every scene above,
trims, one-frame pulses, resolution and depth overrides, cancellation and
a long run of equal inputs. Require identical planes, decoded pictures,
sample counts, timing and audio. Kill on any false equality or banding.
Report per-scene cold elapsed times through flush, geometric mean, worst
regression, coverage including refusals and peak memory. Reject adoption
without repeatable end-to-end gains and acceptable fallback costs.
