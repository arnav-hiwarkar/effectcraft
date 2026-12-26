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

## Running a delivery trial

This is a Linux headless experiment, video only. Use the native
`effectcraft-host` example `svt_render` and an operator-installed
`SvtAv1EncApp` with the SVT 4.0 command line and configuration log.
Supply the SHA-256 of the trusted native executable. The caller runs
that open file through procfs with an empty environment. The installation
must resolve its own shared libraries. It reports the linked SDK version.
Use trusted absolute paths for the renderer, FFmpeg with AV1 header
tracing and libdav1d, and ffprobe. Scoring also requires libvmaf and an
operator-supplied model JSON. No helper or model is downloaded.

```sh
python3 helpers/svt/delivery.py \
  --renderer /opt/effectcraft/svt_render \
  --encoder /opt/svt/bin/SvtAv1EncApp --sha256 "$SVT_SHA256" \
  --ffmpeg /opt/media/bin/ffmpeg --ffprobe /opt/media/bin/ffprobe \
  --project /data/glow.ecproj --comp 3 --regime glow --kbps 6000 \
  --model /data/models/vmaf.json --output /data/results/glow-run-1
```

Use the numeric composition item ID. The regime is a reporting label
only. The renderer inspects the entire composition even for `--regime soft`.
A minimal eligible composition is a full-span, full-canvas solid with a
gradient ramp and final two-axis Gaussian blur, blurriness 12, repeat edge
pixels enabled. For moving layers use a top full-canvas adjustment solid
with the final blur. The gate requires fixed blurriness of at least 8,
full opacity, an unchanged top transform, and generated solid sources.
It allows animated underlying solids and a small effect set including glow
and fractal noise. It rejects expressions, styles and track mattes. The
producer checks every frame for opacity, finite values and complete render.
Use square pixels, even dimensions from 128×128 through 4096×2160,
8 bpc SDR, 1–120 fps with rate denominator at most 1001 and up to 10,000
frames. The whole composition plays once at its native rate.

The control renders at full size. For each candidate the CPU renderer
uses scale 8/D in both axes. Parallel workers sample at clamped bilinear
pixel centres and pass two packed RGBA rows at a time to the existing
BT.709 limited-range converter. This avoids a separate 132,710,400-byte
display-size float image at 3840×2160. That figure is allocation arithmetic.
The full I420 frame and encoder input copy remain. At D=16, the CPU grid
is 1920×1080 and SVT's coded grid is 1920×2160 for 3840×2160 display.

The runner requests preset 8, parallelism level 2, one-pass random-access
VBR and identical key and inter denominators. It pairs D=8 with D=10
through 16, or with just one candidate using e.g. `--denom 14`. Each pipe
pair shares a timeout, and other subprocesses have their own timeout
(default 600 seconds). Use a fresh output directory on a filesystem with
hard links. The runner keeps the encoder logs, verified trial movies
and `measurements.jsonl`. A failed trial stops the sweep with nonzero exit
and publishes no movie for that trial. Earlier completed trials remain.

## Reading results

`render_encode_mux_ns` includes renderer process startup, project load,
render, restore, packing, pipe, encode, drain and MP4 remux. It excludes
planning, verification, reference rendering, scoring and output publication.
The baseline always runs first. File cache, thermal state and one-shot
variance can skew a single sweep. Repeat paired trials on an idle machine
before drawing conclusions. Inspect the decoded pictures and playback
on intended players. The CLI log and per-picture AV1 header evidence must
agree with the request. Unsupported log or trace formats fail closed.

Each scored movie is compared with a fresh full-grid raw render. Use
the same model hash throughout. The runner checks decoded PTS, dimensions,
first key, count, colour and format. Only a faster candidate within 5%
of the actual control video payload and at most two mean VMAF points
below control earns `review`. Missing scores mean `hold`. Both statuses
retain movies for inspection. Neither authorizes shipping, replaces the
multi-rate BD gate or changes default queue behavior.

| Regime | Expected outcome, all unmeasured |
|---|---|
| Demo, title, cards | Reject mixed sources, text and sharp cards, including late text |
| Moving | Try blurred solids and inspect edges in motion |
| Footage | Reject decoded footage and precomps |
| Glow, heavy | Try supported effects under final blur, reject glow alone |
| 4K | Compare D=12, 14 and 16 for nonlinear memory effects and vertical detail loss |
| Alpha, 10-bit, odd | Reject transparent pixels, deep projects and odd display dimensions |

The Rust example includes eligibility and packing tests. The Python tests
exercise hidden references, missing or wrong denominators, encoder fallback
and quality holds using synthetic fields. No runtime results are reported.
