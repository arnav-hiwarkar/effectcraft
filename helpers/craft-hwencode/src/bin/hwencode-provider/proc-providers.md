# Lane 10 · Linux H.264 provider experiment

Hypothesis, unmeasured. A sustained, explicit hardware session may recover CPU time on
encode-bound jobs at the price of a probe, frame copies and two process boundaries.
Measure wall time from launch through publication, CPU time, peak combined RSS and
worst-frame luma and chroma loss at matched video bytes on each device. Compare short
clips and sustained 1080p and 4K exports to the ordinary software path. Reject promotion
without a repeatable wall-time gain on long encode-bound clips at comparable quality.

The host requires a live session before it accepts a matching API. It unlinks the
exchange file immediately after hello, reserves drain space from declared delay and
validates avcC and slice headers itself. An encoder listing proves none of this.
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
encoder, tee, framecrc and H.264 muxers and NV12 conversion. The executable must
be named ffmpeg, without a final symlink, set-id bits or group/world write bits.
The helper executes the open descriptor through procfs, with a cleared environment.
It does not authenticate its contents, libraries or drivers. No binary is bundled.
The operator must ensure the selected implementation is hardware-only. The helper
reports hardware when that explicit encoder has emitted a validated probe IDR in
the still-running process. This trusts the installed encoder contract. There is
no separate vendor property readback or proof of physical execution.

Only progressive H.264 High, 8-bit limited Rec. 709 I420, bitrate mode and even
128×128 through 4096×2160 are candidates. Startup writes eight black frames and
checks the first packet. The remaining probe packets are validated and discarded
as output arrives. The encoder must honor the forced IDR at movie frame zero,
emit a single I-IDR or P slice per packet, preserve frame timing, provide in-band
SPS/PPS and keep them stable. Failures after submission abort the export.
The helper never selects a software encoder. The existing host retains its
pre-submission fallback. HEVC, multi-slice streams and reordering are excluded.

One reusable picture, at most 17 queued packet credits of 4 MiB each, plus
bounded parsing and sample buffers. The host reserves the exchange separately.
Driver and external program allocations remain outside this bound. Each request
has a shared pipe wait budget, 15 seconds for open and 20 for frames or drain.
Cancel is processed between requests. Force-killing the helper bypasses its
child cleanup. The child only receives pipes, never exchange or destination
paths. The host may impose a shorter deadline. This is source-only work.
Compatibility, actual bitrate, quality and performance remain unmeasured.
