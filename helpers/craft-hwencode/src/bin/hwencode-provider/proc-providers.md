# Lane 10 · Linux H.264 and HEVC provider experiment

Hypothesis, unmeasured. A sustained, explicit hardware session may recover CPU time on
encode-bound jobs at the price of a probe, frame copies and two process boundaries.
Measure wall time from launch through publication, CPU time, peak combined RSS and
worst-frame luma and chroma loss at matched video bytes on each device. Compare short
clips and sustained 1080p and 4K exports to the ordinary software path. Reject promotion
without a repeatable wall-time gain on long encode-bound clips at comparable quality.

The host requires a live session before it accepts a matching API. It unlinks the
exchange file immediately after hello, reserves drain space from declared delay and
validates avcC or hvcC and slice headers itself. An encoder listing proves none of this.
Use the same session to encode disposable black pictures and demand a fresh IDR at
the real boundary. Require packet timing and byte counts alongside Annex B. A pipe
can fill in either direction. Read independently, bound both credits, close input,
consume both outputs to EOF and require a successful exit before final acknowledgement.

Kill on any swapped or missing frame, bad seek or decode, wrong parameter sets, depth,
colour or timing, a software provider substitution, or a corrupt destination. Inject
short reads, changing parameter sets, delayed output, an oversized IDR, bad checksums,
extra packets, a stalled writer or reader, exit failure after final output and cancel
during drain. Reject leaks, hangs or memory growth with clip duration. Check probe
state contamination of bitrate and first-GOP quality separately. No runs yet.

## Operator setup and scope

The standalone craft-hwencode package discovers the hwencode-provider binary under
src/bin. On Linux, select it with the native render option
`--video-helper nvenc=/absolute/path/to/hwencode-provider`. Set
`EFFECTCRAFT_HW_PROVIDER=nvenc` and `EFFECTCRAFT_HW_FFMPEG=/absolute/path/to/ffmpeg`
in the launching process. The API in the option and the environment must agree.
Use amf, qsv or vaapi in both places for those routes. For qsv or vaapi also set
`EFFECTCRAFT_HW_RENDER_NODE=/dev/dri/renderD128` to the selected render node.
The implementation restricts QSV to Intel and VAAPI to Intel or AMD. NVENC
selects GPU zero and AMF uses its own default. One provider per launch environment.

Supply a trusted immutable native ELF installation with the relevant hardware
encoder, tee, framecrc and the corresponding H.264 or HEVC muxer. The executable must
be named ffmpeg, without a final symlink, set-id bits or group/world write bits.
The helper executes the open descriptor through procfs, with a cleared environment.
It does not authenticate its contents, libraries or drivers. No binary is bundled.
The operator must ensure the selected implementation is hardware-only. The helper
reports hardware when that explicit encoder has emitted a validated probe IDR in
the still-running process. This trusts the installed encoder contract. There is
no separate vendor property readback or proof of physical execution.

The helper advertises candidate formats separately. Only a successful live
probe establishes support for a particular request. All formats require
progressive limited Rec. 709, even dimensions from 128×128 through 4096×2160
and a positive bitrate or a negotiated HEVC fixed QP. For `encode.frame`, supply tightly packed Y, U and V
planes in order, with sample dimensions and byte strides. The helper
interleaves U and V.

| Codec and profile | Planar exchange | Encoder input and optional surface |
| --- | --- | --- |
| H.264 High | 8-bit planar | NV12 |
| HEVC Main | 8-bit planar | NV12 |
| HEVC Main 10 | Explicit depth 10, low-aligned little-endian u16 | P010 LE, high ten bits |

On Linux and Windows, the matching hello entry lists `surface_formats`.
Use `encode.surface` with the same job, frame and slot and replace `planes`
with `"layout":"nv12"` or `"layout":"p010le"` as advertised. The whole input
slot must contain tight Y followed by interleaved U,V at the same byte
stride as Y. P010 LE requires six zero low bits in every word. Surface and
planar frames may alternate without reopening or changing packet timing.

The encoder must accept the specified format with automatic conversions
disabled. QSV and VAAPI upload it to the selected device. NVENC and AMF
receive system-memory frames. No shared GPU handles cross the process boundary.

The default `EFFECTCRAFT_HW_RATE=vbr` requests the host target, twice that
target as the peak, and one second of peak-rate buffering. Use `cbr` for
equal minimum, average and peak. QSV selects the mode from the rates. The
other backends also receive an explicit mode. The `encode.opened` extension
`requested_rate` records these arguments in kbit/s and kbits. There is no
rate-property readback. For a separate [HEVC fixed-QP trial](../../../../../docs/tessera/astra20-cqp-roi.md),
leave `EFFECTCRAFT_HW_RATE` unset and use the host's `-cqp` selector. The host
checks actual probe and movie slice headers. No ROI is requested.

By default startup writes eleven black frames and checks the first three, including
a forced IDR on the third. Remaining probe packets are validated and discarded
as output arrives. Require another IDR at movie frame zero, a single I-IDR or
P slice per picture, matching frame timing and stable in-band parameter sets.
For HEVC the helper extracts the profile, compatibility, constraints, tier,
level and depth from the SPS and puts VPS/SPS/PPS in hvcC. It accepts one
layer and one temporal level with no reordering. The host validates the full
configuration before input. An open refusal permits host fallback. Failures
after submission abort the export. The helper never selects software.

For the opt-in VBR experiment, set `EFFECTCRAFT_HW_BFRAMES=1`. A moving
probe must demonstrate a reordered pair before a second forced IDR.
The provider reports a one-frame decode lead and an eight-frame output
delay. See the [timing and rejection procedure](../../../../../docs/tessera/bframes.md)
for the required packet order, controls and limitations.

One reusable picture and, from the first planar frame, one reusable chroma
buffer, at most 17 queued packet
credits of 4 MiB each, plus bounded parsing and sample buffers. The host reserves the exchange separately.
Driver and external program allocations remain outside this bound. Each request
has a shared pipe wait budget, 15 seconds for open and 20 for frames or drain.
Cancel is processed between requests. Force-killing the helper bypasses its
child cleanup. The child only receives pipes, never exchange or destination
paths. The host may impose a shorter deadline. This is source-only work.
Compatibility, actual bitrate, quality and performance remain unmeasured.
