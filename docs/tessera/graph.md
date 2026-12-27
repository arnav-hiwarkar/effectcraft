# Exact coverage of opaque solids

## Hypothesis

At `cf5ad2510` a strict export already draws just the front source of a
coincident stack. With `EFFECTCRAFT_TESSERA_GRAPH=1`, a smaller inset under
a larger solid, a repeated panel behind another panel, or a background hidden
by several abutting panels can also lose its source build and warp. For example,
two opaque halves over ten full-frame backplates need only two of twelve cold
draws. This is a work count. Held frames, damage rendering and warm sources can
remove the opportunity, and a later reveal may need a source that was never
warmed. No corpus frequency or elapsed gain is established.

Keep the existing blank, top-level strict CPU export gate and validate the
entire visible stack before removing anything. Require independent, static,
finite, opaque Normal solids at unit resolution, integer translations, exact
in-canvas bounds, unmanaged 8 bpc and unique layer IDs across the comp. Keep
the 64-layer limit including hidden layers. Retain the coincident shortcut by
default. Never enter the extension for preview, clipped draws, persistent
stores, read tracking, profiling, failed, partial or cancelled work.

Each layer writes its half-open rectangle with no input from below. Consider
the output's last writer at each pixel. Membership in every rectangle is
constant from each x or y edge up to the next distinct edge on that axis.
Thus the Cartesian product of the actual left/right and top/bottom edges
contains a representative of every nonempty region inside the union. In each
representative row, visit writers front to back. Keep a writer if it owns any
column still uncovered, then mark its columns covered. Duplicate edges are
harmless. At most 128 column bits, 128 row visits and 64 writers suffice,
with quadratic work independent of canvas area. Recompute after visibility
filtering at every sample. Draw the surviving layers in their original order,
preserving which one, if any, had first-layer rounding.

## Full-canvas covers above blur

An independent case runs under the same strict CPU guards without requiring
the rectangle-union switch. A single unfiltered front solid at the canvas
origin must have exactly the canvas dimensions and full opacity. Lower solids
may carry only static Gaussian Blur and Fast Box Blur with known parameters.
Those operations read their own pixels. Their padded results can extend past
the original rectangles, so the rectangle-union algorithm cannot certify them.
A full cover hides the padding as well. Other effects can evaluate expressions
or read footage that must report an error even when the final image hides it.

For twenty eligible blurred solids below the cover, the model reduces 21
source draws to one. Compare the same stack with a one-pixel reveal, an
opacity change, a filtered cover and a footage-reading effect. Reject on
any changed pixel or missing error. Count cold builds and time complete
exports separately. The work model is unmeasured.

## GPU export hypothesis

The GPU walk already checks individual full-frame solids before damage
planning. In the 960 × 540 hidden scene, the one top solid can hide the
background and all 20 moving blurs. Removing it leaves no proven cover.
The reported four-frame CPU comparison gives no GPU timing.

For this additional proof, GPU export uses the same static 8 bpc solid,
geometry and cache restrictions as the CPU proof. It runs for strict
and non-strict GPU exports. Only coincident panels run by default. The
corpus census found fewer than two scenes justifying a larger proof.
Set `EFFECTCRAFT_TESSERA_GRAPH=1` to measure the union on either backend.
Trace `effectcraft_cover` for writer and hidden-prefix counts. Animated transforms,
footage and mixed stacks keep the existing walk. In particular this
extension cannot skip a moving blur behind several panels. Recompute
at each sample so a cut can expose a previously hidden source.

Test the remaining case where separate panels together cover an earlier
draw. Prove the last writers before building layer buffers, uploading or
retaining a damage prefix. Two abutting panels covering twenty static
blurred solids could leave two draws out of 22. Treat all content through
the highest blur as potentially visible over the entire canvas. A single
uncovered pixel must keep that prefix. A Screen panel must also keep it.
Compare cold upload counts and packed bytes with the ordinary walk, then
measure warm frames and reveals separately. Reject stale history or any
change to pixels, required reads or failure reporting.

## Counterexamples

A one-pixel gap between two panels exposes the background even when their
bounding box fills the frame. A smaller foreground can leave a ring visible.
A fractional edge, opacity below one, a matte, a shutter sample or a changed
parent invalidates a simple overwrite. A covered failed movie still owes a
strict error and file reads. Reject the entire mixed stack. Never infer a
future sample from the current cover. Even opposite exposure shifts can clip
and round between operations, and float Normal can propagate a nonfinite
destination through multiplication by zero. No algebraic combination of
effects, transforms or blends is needed.

## Kill criteria

Compare the enabled and ordinary renderer on contained, tiled, overlapping,
disjoint and coincident stacks, a hole and a one-pixel seam, cuts and reveals,
64 and 65 layers, duplicate IDs, solo and guides, opacity, masks, expressions,
blur, missing media, cancellation and cold and warm draws. Require identical
float bits and packed bytes, errors, warnings, read and publication behaviour.
Stop on any difference, on unexpected preview participation or on failure to
remove actual cold builds. Before promotion require representative hits and
paired whole-export gains after setup and reuse, measuring peak memory and
worst regression across the full corpus separately from stress cases.
