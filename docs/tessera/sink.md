# CPU movie output in row pairs

Native software HEVC offers deferred byte rows by default for strict,
progressive 8-bpc RGB projects with an even render size and no output crop
or resize. Main and byte-source Main10 share this path. Admission follows
encoder selection, so a rejected provider can still use software rows.
Set `EFFECTCRAFT_TESSERA_SINK=0` to disable the offer. An explicit sink
setting wins over `EFFECTCRAFT_TESSERA=0`, which also disables this default.

Native Main10 geometry also defaults on for eligible crops and high-quality
resizes unless explicitly disabled. The broader experiments remain opt-in
on native CPU exports with `EFFECTCRAFT_TESSERA_SINK=1`. The common planar
encoder input also uses bounded row pairs independently of that switch when it receives
a float image for opaque RGB output, including VP9 mean-colour chroma.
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

Both GOP batches and whole movie frames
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
* Opaque WebM VP9 requests mean-colour chroma. Its dedicated writer adds
  four quarter-scaled RGB samples in raster order before computing chroma.
  The last coded row or column repeats at an odd edge. Black encoder padding
  inside the coded rectangle still contributes to the average. RGBA and
  alpha-only output keep their existing paths.
* Byte RGB conversion also accepts standard difference-averaged chroma.
  The encoder fits the top-left overlap into the coded rectangle as it
  packs the runs. It clears any right or bottom padding to black after
  compositing real source pixels. An odd coded edge contributes fewer
  samples to the last chroma cell. Dense runs use the same runtime SIMD
  dispatch as packed frames. This fit performs no resize or filtering.
  Deep sources going to eight bits keep their output dither. Only 8-bpc
  sources may take the byte route to ten-bit codes. Mean-colour chroma
  and alpha delivery keep their established conversion.
* The compositor's original float canvas remains. No work is removed from
  the scene renderer, field sampling, transfer, codec or packet cache.
  Bicubic sampling recomputes taps, which may cost more than the deleted
  traffic. Neither compilation, precision parity nor speed has been measured.

## Horizontal runs in float images

The planar writer can still receive a full float canvas after effects or
compositing. For an even run of 32 to 128 real pixels, check each row
independently. Matching endpoints are only a hint. Require bitwise equality
of every RGBA sample with the first in its row. For dithered output, also
require the packed colour to agree at both extremes of the noise range.
The quantizer is monotone in that range. A fractional grey may fail this
test even if the entire image has a single colour.

Convert the first horizontal cell with its real samples and copy the
result through the run. Each row retains its own luma. A single final
row uses its own two-sample chroma. Mixed padding, odd run lengths and
failed comparisons keep the full conversion. No samples carry across runs.

A qualifying 128-pixel run converts one of 64 cells. On a 3840×3 strip
that is 300 plane quantizations instead of 19,200 if all runs qualify.
The regression test counts calls and compares the planes against ordinary
conversion, then changes one interior pixel per run. The count is a model
until the test runs. Exact comparison still reads the entire source, and
late mismatches can cost an extra read of the run. Measure flat cards,
moving text, dense footage and nearly flat runs separately before drawing
conclusions about export time.

## Byte canvases and sparse coverage

The later byte path shares the same opt-in switch. Settled CPU jobs can
finish fresh progressive draws directly when the 8-bpc canvas already has
the even output geometry and transfer. Non-strict draws still render each
request separately. Only strict jobs can use preview hits, held pictures
and card patches. CPU draws can feed planar input, VP9 mean-colour input,
or owned NV12 and P010 byte surfaces. A lease request that resolves to
owned NV12 after CPU selection follows the resolved input.

An attached accelerator alone does not disqualify a CPU choice. Short
jobs below twelve frames use the project's GPU when Auto has yet to
choose. A fixed CPU choice can use rows at any length. Nested comps
continue to render into their parent. Only the final output canvas is
eligible for conversion. GPU draws, deferred readbacks and timed frames
keep their existing rendering paths.
A GOP draw that needs a float canvas returns that image to the float sink.
File dependencies, including those of reused references, remain attached
to the corresponding display indices.

* On a clear canvas at least 256 columns wide with multiple layers still
  deferred, group their clipped landing intervals by which half contains
  the first column. Enclose each group in whole 2×2 cells. A gap of at
  least 128 columns keeps the groups separate. Otherwise draw one span.
  Each warp is drawn once in its original order, including warps crossing
  the midpoint. Sampling and dissolve noise retain canvas coordinates.
  No layers on either row means no second traversal of the stack.
* Both spans fit in one row-pair scratch allocation. Trim them independently.
  Planar output leaves the initialized middle intact. NV12 and P010 fill
  each gap once as they advance left to right. A fully trimmed left span
  therefore cannot leave a hole or overwrite the surviving right span.
* On a populated canvas, scan both raw premultiplied rows inward in
  16-pixel blocks, including the short tail. A uniform pair already uses
  the original fill beneath deferred layers. For a nonuniform pair with
  at least 64 columns of flat margins, include all active warp footprints
  in the retained span, then copy and composite just that interval. Fall
  back to the whole pair for small margins. The original full-row API
  remains available. A second comparison after flattening can still find
  equivalent colours. Repack the interval only when at most half remains.
* Convert a real 2×2 fill cell once per picture. The other cells still use
  the established raster-order sums. Semiplanar output uses the same byte
  matrix on its owned NV12 or P010 surface. P010 stores little-endian
  high-aligned words. Scale the unrounded matrix result before quantizing.
  RGB8 (166, 168, 0) gives Y10 of 598, while shifting Y8 gives 600. This
  route carries byte-derived codes. A deep render keeps its separate float
  conversion. Alpha delivery and odd coded sizes stay outside this path.
* Semiplanar output fills missing cells from the two Y pairs and one
  UV pair of the converted background. It no longer constructs templates
  three pitches long or copies them underneath active pixels.

## Finished float images in strict CPU jobs

Shared movie frames and cold planar references can finish on a float canvas
after styles, mattes or an output transform. For 8-bpc RGB output the
renderer now offers that image to the movie writer just before flattening.
The writer rounds through byte RGB for planar 4:2:0, NV12 and P010. Ten-bit
codes here still have an eight-bit source. This avoids a 33,177,600-byte
RGBA temporary at 3840×2160. The original image and output planes remain.
Byte draws keep their own path. If the writer declines, the same draw is
packed normally. Partial damage and straight alpha still use the old path.

For equal-size undithered planar output, two probes can select bands of
up to 16 row pairs. Compare every float component of both rows before
copying the cached luma and chroma. A single last row always converts.
Identical horizontal gradients can skip 15 out of 16 conversions per
full band. Reading two float pairs costs 32 bytes per pixel
compared, plus plane copies. Measure dense footage and letterboxed frames
alongside titles before drawing conclusions about throughput.

## Repeating packed input

Separate from the deferred path, `Input::of_rgba8` can deliver already
flattened pixels to the planar converter. For even pictures at least
128×16, a repeat at the top and another near one third or two thirds of
the height can select bands of up to 16 row pairs. Within each band,
compare the entire current pair with the last converted one. Only exact
equality permits copying Y, U and V. Any change triggers fresh conversion.
This includes any position-dependent dither already present in the bytes.
Odd geometry and VP9 mean-colour conversion retain their own edge rules.
There is no frame history, scheduling dependency or retained allocation.

## Traffic recount against integration 6e16b0b4a

Count logical bytes per even coded pixel, starting with the named source.
Let P be the 4:2:0 payload, 1.5 for eight-bit and 3 for ten-bit words.
Include one final encoder read and one destination initialization for a
fresh vector. Count bounded RGBA scratch writes and reads. Exclude source
rendering, register temporaries, allocator internals, cache behavior,
padding, codec internals and transport. These source estimates are unmeasured.

| Input or operation | Formula | Eight-bit | Ten-bit |
|---|---|---:|---:|
| Packed RGBA8 to fresh planes, no repeat | 4 + 3P | 8.5 | 13 |
| Matched repeat, two RGBA reads and a plane copy | 8 + 4P | 14 | 20 |
| Float to planar through rounded byte runs | 16 + 8 + 3P | 28.5 | 33 |
| Direct float to matching surface or native deep planes | 16 + 3P | 20.5 | 25 |
| Clear, no pending layers, planar fill only | 2P | 3 | 6 |
| Uniform retained base, no pending layers, planar | 4 + 2P | 7 | 10 |
| Same base, semiplanar with old templates | 4 + 4P | 10 | 16 |
| Same base, semiplanar with margin fills | 4 + 3P | 8.5 | 13 |
| Held planes, conversion already done | P | 1.5 | 3 |

A repeated pair spends more logical bytes to skip arithmetic. Add probe
reads and any failed comparisons. A 2160-row invariant frame at 16 pairs
per band requires 68 conversions for 1080 pairs, about 15.9× less matrix
work. Additional workers may reduce the band size. A letterboxed movie
can trigger probes but miss most reuses. Test it as a regression control.

For a nonuniform base, let A be the fraction copied to scratch after the
warp union, C the fraction converted after packed trimming, and Q and R
the raw and packed fractions scanned. Count 4Q for raw inspection, 8A
for copies, A for a finite-background opacity scan, up to 8A more for
translucent block repacking, 4R for packed inspection and 4C for the
matrix read. Add 8C if the scratch rows move. Add (2 + C)P for planar
output or 3P for semiplanar output. Pending layer sampling and blending
are extra. Semiplanar fill stores cover only the omitted fraction.
The old template copy alone read and wrote 2P on each partial pair.

For a 3840×2160 nonuniform base with an aligned 320-pixel strip on every
row and no wider overlay, the copy and flatten span shrinks twelvefold.
The earlier packed trim could already skip the same matrix work. Raw
margin inspection and encoder work remain. With fully opaque pixels,
budgeting Q + R = 1, no relocation and A = C = 1/12, the planar
estimate is about 8.2 or 11.3 B/px. A full-width pending warp erases
the copy saving. Uniform pairs were already narrow on the integration base.

Two 96-column landing intervals at opposite edges of a 3840-pixel clear
canvas leave 3648 columns between them. A touched pair needs 1536 bytes
of active RGBA scratch instead of 30,720. This is a 20× reduction in
initialized pixels for that pair. Capacity can stay high after a dense
pair. The planar output still has a full background fill, and semiplanar
output still writes every destination cell. The two groups can each
contain gaps. Compare dense stacks, short gaps, midpoint crossings and
one-sided rows to catch extra dispatch and grouping costs.

For comparison, a deferred clear canvas with 184 occupied rows and a
324-pixel covered span at 3840×2160 already needed at most 59,620 matrix
inputs including the fill cell. Vertical culling alone needed 706,560.
This earlier saving cannot also be attributed to the new raw margin scan.

The [earlier boundary audit](astra20-fused-sink.md) counted 7 B/px for
a hypothetical 1.5-byte decoder write, 1.5-byte read and 4-byte canvas
write. Add the packed row above and the totals become 15.5 and 20.
Native deep rendering cannot be inferred from that byte-canvas model.
The historical 41 to 12–16 estimate is not a general pipeline bound.
For an odd picture, use (width × height + 2 × ceil(width/2) × ceil(height/2))
samples per frame before storage width. Preserved alpha has its own payload.
Count each helper exchange, extra readback or frame copy separately.

Reject on changed plane codes, frame order, stale old footprints, a lost
file dependency or missing end-of-frame calls. Compare both full and
patched draws, reordered GOPs and repeated visits with and without the
disk cache. Separately count visited rows, converted cells and bytes moved.
Measure wall and peak memory across the whole export before promotion.
No speed, RSS or decoded-output result is claimed here.
