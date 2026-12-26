# GPU adjustment crops

Native GPU exports automatically consider small pointwise and
sampled Gaussian adjustments even when missing footage is allowed. Set `EFFECTCRAFT_GPU_ADJUST_CROP=0` to disable
the hybrid path or `1` to include the wider experimental cases below.
Deferred readback and browser renders keep ordinary placement. Enable trace logging for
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

For a full unmasked adjustment solid, the renderer can prove constant
white coverage from the source grid and a whole-pixel translation before
requesting a layer image. With a small Alpha or Luma track matte, only
the provider needs placement. An inactive provider gives empty coverage.
An inverted provider leaves the exterior visible and declines this shortcut.
A provider source over 524,288 pixels also declines it.

The input rectangle expands coverage by the sum of blur radii across the
stack, clipped to the canvas. Eligible stacks contain known pointwise
effects, two-axis Gaussian blur or two-axis Fast Box blur with an integral
scaled radius. Expressions, nested or clipped renders, other spatial passes,
directional or fractional box settings, large sweeps and unsupported
providers keep ordinary compositing. Automatic mode excludes running
box sums. The input and rasterized solid sources must each fit a quarter of
the canvas and 524,288 pixels. The white coverage proof can skip a larger
source entirely. Experimental mode admits inputs up to half the canvas. The trimmed host coverage may use at most 8 MiB. Computing the
bounds can itself allocate a larger host image. Out-of-range or nonfinite
Screen coverage requires a CPU redraw because the resident GPU matte
clamps coverage and CPU Screen uses the original values.

## Device work and validation

The CPU compacts the owned coverage in place. Uploading one f32 per pixel
takes at most 2 MiB, with a 16-byte minimum buffer. The transfer counters
include that padding. A device limit or unavailable shader leaves the
canvas untouched for CPU retry.

The effect stack reads the backdrop with its halo in working space.
The final kernel reads the canvas at the absolute coverage origin and
the adjusted texture at the halo inset. A return colour conversion first
crops the adjusted texture and resets its inset. Normal interpolation or
Screen compositing and eligible rounding share one patch dispatch.
A private canvas leased exclusively by the current command encoder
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
