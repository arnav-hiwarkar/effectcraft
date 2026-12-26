# CPU movie output in row pairs

Base `cf5ad2510`. Source proposal, unmeasured. Enable with
`EFFECTCRAFT_TESSERA_SINK=1` on native CPU exports. Leave off by default.

## Theory

The compositor already produces premultiplied floats in output transfer space.
The existing deep packer goes directly from those floats to Main10. There is
no RGBA8 conversion to remove there. The output module can still materialize
a second full float image for crop, transparent extension or high quality
resize. Sample those coordinates while compositing over the background and
writing the final limited-range BT.709 4:2:0 planes. Keep the same 2×2 cell
order and quantize once. Specialize complete row pairs for RGB so ordinary
deep output also avoids per-sample channel and padding decisions. Finish
inside the render slot so capped batches hold packed pictures between stages.

For a crop or resize with P output pixels, eliminating that image removes
16P bytes of float storage and its producer write and consumer read, up to
32P logical bytes at matching coded size. Repeated filter taps still cost
work. The original render and the final planes still exist. An unchanged
Main10 frame has **zero** extra full images to delete.

A separate route from floats through byte RGB to 4:2:0 can keep those bytes
in a bounded block of two rows. This removes the 4P-byte RGBA8 allocation
while preserving byte rounding and position-dependent dither. It still
computes the bytes. A byte render destined for ten-bit storage has only
byte source precision. Never direct true Main10 through this route. Keep
existing packed-canvas and partial redraw paths intact. These estimates
describe separate cases and say nothing about wall time, DRAM or peak RSS.

## Failure cases

Two greys in the same 8-bit bin can yield different Main10 luma. A shortcut
through bytes or scaling rounded luma loses that distinction. Reassociating
chroma additions can flip a rounding tie. A one-pixel red image over green
has black codec padding, but transparent extension from a negative crop
edge shows green. An odd final cell uses just the coded samples present.
NaN alpha has different treatment in the byte and deep paths. Dither must
use image coordinates across block boundaries. A high quality reduction
can require a box prefilter, and sampling the uncropped source across a
crop boundary can leak excluded pixels. Keep unsupported geometry on the
ordinary path using the already rendered image. Preserve field order,
read tracking, held frames and immutable HEVC cache ownership.

## Kill criterion

Reject on any changed plane word, packet, native decode, seek, timestamp,
colour tag, refusal, cancellation or output replacement behavior. Compare
sub-byte ramps, saturated chroma, transparent and non-finite pixels, HDR,
fractional alpha, coloured backgrounds, single and odd sides, crop, padding,
resize, held runs, late GOP divergence and capped batches. Compare both
shared and owned planes. Include GPU, byte, matte and unsupported geometry
controls. Require evidence of the actual branch and eliminated allocation
in addition to full digests. Compare exact heads on the same runner with
five counterbalanced cold pairs per scene and report wall and peak RSS
including the worst regression. Do not promote without repeatable export
benefit, or if controls regress materially or the memory bound is exceeded.

## Implemented scope

The job reads the switch once. Both GOP batches and whole movie frames
require a settled CPU renderer, RGB channels, synchronous rendering and no
per-frame timings. The movie path still resolves holds and partial redraws
first. The opt-in GOP hold path also takes precedence. Neither a retained
packet nor a shared picture proves that a conversion ran.

* Deep Main10 accepts 16/32-bpc renders. It handles crop without resize,
  unchanged geometry and uncropped bicubic resize without a box prefilter.
  It computes chroma differences in float and rounds in ten-bit units.
  It handles odd coded dimensions, clips oversized input and writes black
  beyond the output module's image. Crop plus resize, bilinear resize and
  prefiltered reductions use the original geometry and packer.
* Byte RGB conversion accepts matching even image and codec dimensions
  and standard difference-averaged chroma. It reuses the raster packer
  and row-pair converter with 128 pixels per row and 1 KiB of RGBA scratch.
  Deep sources going to eight bits keep their output dither. Only 8-bpc
  sources may take the byte route to ten-bit codes. Odd byte frames, size
  mismatches and mean-colour chroma retain their established conversion.
* The compositor's original float canvas remains. No work is removed from
  the scene renderer, field sampling, transfer, codec or packet cache.
  Bicubic sampling recomputes taps, which may cost more than the deleted
  traffic. Neither compilation, precision parity nor speed has been measured.
