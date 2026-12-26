# GPU adjustment crops

Set `EFFECTCRAFT_GPU_ADJUST_CROP=1` on a native GPU render to try bounded
adjustments. The experiment is off by default. Enable trace logging for
`effectcraft_gpu` to see the coverage and input rectangles, whole-canvas
refusal reasons and CPU retries. An admitted crop uses CPU coverage and a
GPU backdrop. The usual effect dispatcher still handles unsupported GPU
steps on the CPU.

## Bounds and fallback

The renderer uses its existing placement, motion-blur accumulation, track
matte and alpha trimming for a small independent 2D adjustment solid.
Normal and Screen are eligible. An independent solid matte can use any of
the four alpha or luma modes. A canvas-sized masked solid at identity can
use the nonzero source alpha bounds as a placement clip. Fractional and
moving placements go through the ordinary isolated warp.

The input rectangle expands coverage by the sum of blur radii across the
stack, clipped to the canvas. Eligible stacks contain known pointwise
effects, two-axis Gaussian blur or two-axis Fast Box blur with an integral
scaled radius. Expressions, nested or clipped renders, other spatial passes,
directional or fractional box settings, large sweeps and unsupported
providers keep ordinary compositing. The input may cover at most half the
canvas and the per-adjustment RGBA32F coverage upload may use at most 8 MiB.
Computing the bounds can itself allocate a larger host image.

## Device work and validation

The effect stack reads the backdrop with its halo in working space.
Conversion back, matte application and final mixing need only the covered
pixels. A private canvas leased exclusively by the current command encoder
can receive the patch in queue order. Shared, escaped, foreign, uploaded
and clear textures require a fresh destination and a canvas copy. A patch
retains the rounded-depth tag only when both regions are rounded alike.
An unexpected effect size, scale or origin leaves the original untouched
for a CPU redraw.

Compare flag off and on with the CPU reference at the same scale and frame
time. Include a moving layered title with all four matte modes, Screen,
one masked full-size solid, five small blurred adjustments, odd canvas
edges, half scale and 8/16/32 bpc. Keep dense footage, unbounded glows and
displacement as controls. Check exterior pixels, host upload bytes, command
counts, peak memory, and complete export wall time including drain. Box
sums can round differently at a new starting position. The existing GPU
comparison tolerances apply. No measured speed or parity result is available.
