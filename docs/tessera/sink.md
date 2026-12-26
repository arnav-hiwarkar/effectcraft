# CPU movie output in row pairs

The deferred compositor and geometry optimizations are opt-in on native CPU
exports with `EFFECTCRAFT_TESSERA_SINK=1`. The common planar encoder input
also uses bounded row pairs independently of that switch when it receives
a float image for opaque RGB output with difference-averaged chroma.
Both are unmeasured.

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

For ordinary H.264, HEVC and AV1 planar input, `Input::pack` keeps intermediate
RGBA8 in two runs of up to 128 pixels. At matching size this removes the
4P-byte RGBA8 allocation. With S source pixels and P coded pixels at
different sizes, it removes both the 4S-byte source pack and the 4P-byte
fitted pack, including the serial copy of the overlap. A 3839×2159 source
padded to 3840×2160 previously allocated 66,331,204 bytes across those
two buffers. Each active row pair now needs at most 1 KiB of RGBA scratch.
It still computes byte values for visible pixels, preserving rounding and
position-dependent dither. A byte render destined for ten-bit storage has only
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
* Byte RGB conversion accepts standard difference-averaged chroma.
  The encoder fits the top-left overlap into the coded rectangle as it
  packs the runs. It clears any right or bottom padding to black after
  compositing real source pixels. An odd coded edge contributes fewer
  samples to the last chroma cell. Full cells use the same runtime SIMD
  dispatch as packed frames. This fit performs no resize or filtering.
  Deep sources going to eight bits keep their output dither. Only 8-bpc
  sources may take the byte route to ten-bit codes. Mean-colour chroma
  and alpha delivery keep their established conversion.
* The compositor's original float canvas remains. No work is removed from
  the scene renderer, field sampling, transfer, codec or packet cache.
  Bicubic sampling recomputes taps, which may cost more than the deleted
  traffic. Neither compilation, precision parity nor speed has been measured.

## Byte canvases and sparse coverage

The later byte path shares the same opt-in switch. Strict CPU jobs can
finish full progressive draws directly when the 8-bpc canvas already has
the output geometry and transfer. This also applies to cold references for
certified holds, with card patches still eligible on subsequent passes.
A GOP draw that needs a float canvas returns that image to the float sink.
File dependencies, including those of reused references, remain attached
to the corresponding display indices.

* On a clear canvas, enclose the pending layers' clipped horizontal spans
  per row pair. Round out to whole chroma cells. Preserve canvas coordinates
  for sampling and dissolve noise. Disjoint spans still include their gap.
* An already drawn byte canvas or a shared adjustment background supplies
  **both full rows**. Composite pending layers in order. Its first pixel
  supplies a proposed fill colour. Compare both finished rows against this
  colour in blocks of 16 pixels, including the final short block. A single
  unequal byte retains the entire block. Keep dense pairs in place when
  moving the remaining data would copy more pixels than conversion saves.
* Convert a real 2×2 fill cell once per picture. The other cells still use
  the established raster-order sums. Semiplanar output uses the same byte
  matrix on its owned NV12 or P010 surface. P010 stores little-endian
  high-aligned words. Scale the unrounded matrix result before quantizing.
  RGB8 (166, 168, 0) gives Y10 of 598, while shifting Y8 gives 600. This
  route carries byte-derived codes. A deep render keeps its separate float
  conversion. Alpha delivery and odd coded sizes stay outside this path.

### Traffic model and rejection criteria

At the boundary of an existing RGBA8 canvas, expanding it to RGBA32F
and consuming the image costs 4 + 16 + 16 bytes per pixel before output.
Reading the byte canvas once costs 4. The difference is 32 logical bytes
per pixel **only where the old path actually expanded**. Both paths add
1.5 for an 8-bit 4:2:0 destination or 3 for ten-bit words. The model
excludes zeroing, template initialization, the two-row scratch (up to
8 × width bytes per active consumer), compaction, source layers, cache
traffic, codec and transport. Some direct byte exports already avoided
expansion. See the [earlier boundary audit](astra20-fused-sink.md).

For a 3840×2160 frame, 184 occupied rows and a 324-pixel covered span
per row predict at most 59,620 converted pixels including the fill cell.
Vertical culling alone still converts 706,560 foreground pixels. This is
a falsifiable work-count example. Any full-frame background scan, copy,
render, encode or mux still costs time. A tenfold reduction in conversion
cannot by itself establish a tenfold export gain.

Reject on changed plane codes, frame order, stale old footprints, a lost
file dependency or missing end-of-frame calls. Compare both full and
patched draws, reordered GOPs and repeated visits with and without the
disk cache. Separately count visited rows, converted cells and bytes moved.
Measure wall and peak memory across the whole export before promotion.
No speed, RSS or decoded-output result is claimed here.
