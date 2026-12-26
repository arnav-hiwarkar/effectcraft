# CPU movie surfaces and the byte budget

Source analysis at base `098462fc1`. All results below are estimates or
proposed falsifiers. No build, measurement or device validation was run.

## Where the work went

The base already has a float writer and per-job NV12 and P010LE negotiation.
On a strict 8-bpc CPU movie, `Cx::shared` can instead call
`comp_frame_cpu_packed` and then `Input::of_rgba8`. The negotiated NV12
case fell through to RGBA. A held picture avoided drawing again but
`Pixels::planes` converted it on every submission. Damage cloned and
patched RGBA before another full conversion. The 8-bpc to ten-bit path
already held planar ten-bit data and had no such repeat cost.

The new byte path uses the existing RGB lookup and luma/chroma kernel over
two rows, writing tight Y and interleaved CbCr directly. A partial redraw
copies the immutable surface and replaces only complete 2×2 cells. The
renderer's damage rectangle already expands to whole cells on an even
canvas. A certificate can carry a picture across windows only at matching
job, dimensions, layout and byte length. There is no pointer-based cache
of exchange-file contents. The helper still receives every display index.

An 8-bpc job can return a float image during Auto selection or a GPU
retry. At matching geometry, round the composited RGB in the surface writer
before the matrix to preserve the byte canvas contract. This avoids an
extra RGBA8 image on the P010 retry. At a size mismatch keep the existing
fit and black padding. GPU planar results remain valid in the same job.

## Precision boundary

* Byte RGB to P010 uses four times the **unrounded** limited-range code,
  rounded once and shifted into bits 15 through 6, little endian. RGB
  (166, 168, 0) gives Y10 of 598. Widening rounded Y8 gives 600. The
  receipt identifies byte-derived ten-bit codes. Encoding ten bits cannot
  restore missing source precision.
* A 16/32-bpc render targeting ten bits uses the separate float matrix,
  including on planar retry. A byte surface cannot serve that job. Reject
  an unexpected RGBA8 submission to a ten-bit hardware session. Preserve
  position-dependent dither for a requested eight-bit output from deep RGB.
  A deep project setting alone cannot establish the precision of its clips.
* Existing admission still requires progressive RGB and limited Rec. 709
  with even coded sides. Composite fractional coverage over the requested
  background. Reject an alpha-preservation request. Never treat an odd
  visible edge as an extra chroma neighbour. A padded even coded picture
  uses the established geometry path. Provider refusal before frame one
  can fall back at the requested depth. An error after submission ends the
  job. A profile label alone cannot prove absence of banding.

## Reconstructing 41 → 12–16 B/px

Count one read or write for each active logical byte. These are lower bounds
on the named passes. Exclude allocation initialization, row padding, caches,
intermediate register or stack values, and all unspecified stages. Retained
capacity is a separate quantity. A zero-filled destination can incur another
destination-sized write. This accounting does not predict DRAM traffic.

| Boundary per even output pixel | NV12 | P010LE |
|---|---:|---:|
| Finished opaque RGBA8 read plus surface write | 4 + 1.5 = 5.5 | 4 + 3 = 7 |
| Returned RGBA32F read plus surface write | 16 + 1.5 = 17.5 | 16 + 3 = 19 |
| Retained payload, previously 4 for the RGBA branch | 1.5 | 3 |
| Immutable copy plus conversion of fraction d of the image | 3 + 5.5d | 6 + 7d |
| Additional conversion per unchanged held display sample | 0 | 0 |
| Exchange payload each way, even for a hold | 1.5 | 3 |

The historical 41 is a rough model. Decode into RGBA8 (5.5), expand to
float (20), a canvas pass (4–16), flatten read (4), and conversion (5.5)
sum to 39–51 before effects. A separate flatten write costs another 4
where present. Some paths already avoid stages. Do not add the held
buffer's size to traffic. The 12.5 target assumes a resident 1.5-byte
decode write, one 1.5-byte read into a 4-byte canvas, then a 5.5-byte sink.
One encoder read brings that to 14. An extra canvas pass, float expansion
or more transport can exceed 16. This lane implements only the sink term.
Even its float input read alone consumes the upper bound.

The helper path still writes and reads an exchange file. The installed
provider can skip the planar chroma scratch and interleave, plus a luma
shift on P010. VideoToolbox can read directly into pitched planes. The
P010 alignment scan, pipe or driver, and hardware encoder still cost work.
A 3840×2160 surface holds 12,441,600 or 24,883,200 active bytes compared
with 33,177,600 for RGBA8. That does not establish a peak RSS reduction.

## Where to try to disprove it

| Regime | Prediction and counterexample |
|---|---|
| Demo and dense moving scenes | Little hold reuse. Parallel conversion may contend with rendering. Reject on excessive wall or RSS regression. |
| Titles and held cards | For H identical display samples the former RGBA-to-NV12 branch can reduce H conversions to one. H ≥ 10 is a tenfold **work count** candidate only. If conversion was a small wall fraction, it cannot yield a large export win. |
| Moving cards | Compare damage and full renders after an offset patch and a one-frame escape. Copy traffic alone erases the advantage over full conversion beyond d = 5/11 for NV12 or 1/7 for P010 at the same byte input boundary. The cost of drawing the unchanged region differs. |
| Footage and heavy effects | Decode, transfer, float processing and helper throughput can dominate. A GPU planar hit or provider without surfaces is a control. |
| 4K and small budgets | Record active queue depth, simultaneous pictures, allocator peak and process-tree RSS. A patch still clones a full surface. |
| Alpha, odd and deep | Exercise translucent edges, alpha-output refusal, odd visible and coded sizes, black padding, fractional coverage, 1024-step ramps and saturated chroma. Compare full and patched words, including low bits and UV order. |

The new source cases compare byte surfaces with interleaved planar output,
a float retry with the byte compositor, deep ramp words with the independent
deep packer, and held windows with fresh pictures after a layout change.
Reject any differing pre-encode code, missing sample, stale reference,
banding, depth loss, tag mismatch or changed seek, drain or cancellation
behaviour. Independently decode and inspect gradients at matched settings.
Measure cold pairs on the same device and report per-scene wall, geometric
mean and worst regression. Submission receipts establish payload counts.
They cannot prove how often the converter ran. Trace conversions separately
from holds and helper I/O before attributing a speedup.
