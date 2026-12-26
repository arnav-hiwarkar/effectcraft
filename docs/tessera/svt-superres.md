# Reduced render and fixed AV1 super-resolution

## Hypothesis before implementation

The fork at 4effd9b3b already has the probed shared-memory provider,
retained planes and the BD gate. Its low-delay CBR contract requires one
shown picture per packet and rejects super-resolution. Keep that invariant.
The [SVT parameter guide](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.0.0/Docs/Parameters.md)
defines separate fixed denominators for keys and other pictures. The
[SVT processing diagram](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.0.0/Docs/Appendix-Super-Resolution.md)
starts from display-sized input. SVT has historically
[refused super-resolution in low delay](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/e7a8dca36451c5ec6a5e096a38bfc0992395c545/Source/Lib/Encoder/Globals/EbEncSettings.c).
Use an isolated one-pass random-access VBR delivery experiment. Its
reordered output must never enter the shared provider's packet validator.

The [AV1 frame semantics](https://github.com/AOMediaCodec/av1-spec/blob/master/07.bitstream.semantics.md)
distinguish coded width and output dimensions. Setting source width to
the narrower value alone would deliver the wrong movie. Render on the
engine's smaller, aspect-preserving CPU grid, restore the display raster
for SVT, then request normative horizontal scaling on every coded frame.
The decoder restores width. The initial render also loses vertical detail.
This is explicitly lossy and restricted to soft, opaque 8-bit graphics.

**Win to challenge.** Denominators 10 through 16 versus full-size 8 at
the same preset and target. At 16, 4K rendering could visit one quarter
as many output pixels and encode roughly half the columns. Full-grid
reconstruction, packing, encoder resampling and restoration still cost
time. These reductions do not multiply into an 8× wall win. Kill a 10×
claim from pixel count alone. Look for nonlinear memory cliffs at UHD.

**Disproof.** Compare cold wall, bytes and independently decoded quality
against the full-render control, including a full-render reference for
VMAF. Hold if VMAF drops over two points, the actual bitrate drifts,
the stream misses its denominator or time grid, or a viewer finds
unacceptable edge loss. Check the actual frame headers with
[trace_headers](https://ffmpeg.org/ffmpeg-bitstream-filters.html#trace_005fheaders).
No inference of successful scaling from an encoder's exit status.
Reject crisp titles, cards, nested content, unblurred footage, odd sizes,
alpha and high depth. Challenge glow, animated blurred solids, heavy
effects and 4K separately. No measured result or promotion.
