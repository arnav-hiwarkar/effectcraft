# GPU export admission measurements

## Damage

Use the `effectcraft_damage` trace on a GPU export with the layer cache.
The counts describe the eligible prefix only. The renderer compares ordered
immutable inputs and warp uniforms in both frames. The bounds include the
sampling margin. The trace groups dirty 16 × 16 tiles into prospective
64 × 16 pack groups and their enclosing rectangle. CLEAR has no current draw,
SOLID has a uniform opaque top draw covering the tile, COVER has a varying
opaque top draw covering it, and DRAWN includes every uncertain case.
Classification scans prepared CPU bodies only when tracing. Disable tracing
for timings. Neither these classes nor output comparisons permit skipping a
draw. Keep the existing replay and movie slot policies pending a paired run.

Run `python3 bench/gpu_quality.py FILE...` with NumPy and 1920 × 1080 I420
files. In 59 consecutive pairs per scene from the archived 0.27.1 ProRes
decodes, the fraction of canvas touched by a difference on any plane was

| Scene | 2 × 2 cells | 16 × 16 tiles | 64 × 16 groups | Enclosing groups |
| --- | ---: | ---: | ---: | ---: |
| cards | 1.39% | 2.67% | 4.36% | 9.91% |
| demo | 5.47% | 12.82% | 21.39% | 56.20% |
| moving | 10.44% | 13.97% | 18.77% | 52.40% |
| title | 3.97% | 4.83% | 5.24% | 8.23% |

A dense grain control touched 100% of all four grids across 59 pairs.
The 239-pair mixed sequence, which reuses the four scenes and includes
cuts, touched 13.54% of pack groups versus 32.54% for their rectangle.
Do not count this sequence as independent scene evidence.

These post-render measurements include the partial last row. They give
neither a semantic hit rate nor a GPU timing. Require zero missed pixels,
at least 1.1× geometric mean speedup on sparse draws, at most 2% dense
regression and bookkeeping below 10% of the work saved before expansion.

## Quality counterexamples

The same script runs synthetic numerical models without any files.

* A one-pixel line translated by 24 pixels over a uniform shutter has
  mean error 0.0415 codes for 24 endpoint samples versus 0.0499 for
  recursively filtered midpoint samples against 600 direct samples.
  On bars with eased motion, peak error rises from 8.09 to 26.22.
  Reject this shortcut even for uniform axial motion. There is no
  approval for diagonal movement or rotation.
* Two successive flat layers with constant alpha per cell reach two codes
  of chroma error when each blend is rounded in 8-bit limited Rec.709
  planes, compared with quantising RGB after each layer and converting once.
  A single layer stayed within one code in this sample. Decoded frames
  supply no source alpha and cannot establish 50% eligible drawn area.

## Movie tail comparison

Run the same GPU export twice in separate processes, with
`EFFECTCRAFT_GPU_MATERIALIZE_TAIL=1` for the control and unset for the
existing fusion policy. The control draws the last layer into the normal
RGBA32F canvas before packing. Inspect the `effectcraft_gpu` trace for
actual fusion, full/patch/hold, logical pack texture reads in bytes,
staging copies and mapped bytes. The counters exclude drawing, cache
traffic and encoder input copies. Check pixels and paired whole-export
time with tracing off. A run with no fused frames provides no evidence
of a gain. For a third run, set only `EFFECTCRAFT_GPU_BGRA_FIRST=1` on a native
unresized NV12 hardware export. This draws into a BGRA8Unorm attachment
before packing with the existing NV12 compute shader. Both commands share
one command buffer. One attachment per context is cached up to 32 MiB
and released on trim. A 3840 × 2160 run should report `bgra_bytes=33177600`
and map 12,441,600 bytes per frame. Relative to the RGBA32F control, this
adds one 4-byte write and read per pixel on device. Reject any run with
a missing receipt or different NV12 bytes. P010 and resized exports keep
their original precision and filters. This isolates the GPU intermediate
while holding encoder input and lease delivery fixed. Direct hardware BGRA
ingest requires a separate endpoint comparison. No hardware timing or
preferred default has been established.

## Pixel-boundary shutter gate

Split uniform unit-scale translation at integer pixel boundaries, evaluating
each piece at its midpoint for axial motion or at two Gauss nodes for
diagonal motion. The continuous integral can still differ from the product's
discrete endpoints. The script compares a one-pixel checker and a hard edge
over 24 × 24 subpixel starts per case. At 1.25, 2, 4 and 8 pixels of travel
the worst axial differences were 5, 8, 8 and 8 codes. The two diagonal slopes
reached 7 codes. Reject against the one-code limit before timing.

## Local adjustment patch

On integer GPU export with a translated unmasked white adjustment solid,
derive the bounded input from the ordinary single bilinear warp. Require
a Normal blend, no track matte, no expressions or colour-space round trip,
and either the renderer's pointwise effect proof or known Gaussian and
Fast Box Blur support. Add the tap radii per axis through the stack.
Preserve the original start on each axis that uses running sums.
The crop including all margins and prefixes must be smaller than a
quarter of the canvas to budget for copies.
Compute coverage from the original sample centres in the final mix, then
quantise in the same pass. Only a private, already quantised canvas can
accept an in-place patch copy. A shared canvas gets a fresh full-sized mix.
Recompute placement, parameters and eligibility on every draw.

For a pointwise adjustment on a 120 × 90 solid at a fractional translation in a 1920 × 1080 frame,
the model bounds effect input by 123 × 93 pixels before clipping, or
0.55% of the canvas. This excludes crop and composite traffic. No measured
speedup. In 1,200 modelled float32 sliding-sum crops, restarting with
only the radius changed bits in 925 cases. Keeping the prefix changed
none. The model covers both per-row and blocked per-column accumulation.
The GPU differential test also checks a far-corner fallback when preserving
both prefixes would consume the whole frame.
