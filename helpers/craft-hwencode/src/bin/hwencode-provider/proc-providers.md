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
and a positive bitrate, negotiated HEVC fixed QP or capped HEVC target quality.
For `encode.frame`, supply tightly packed Y, U and V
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
rate-property readback. The bridge reports `applied_rate` and `rate_readback`
as null. Older bridges may omit both. The host rejects non-null claims, since
the pipe cannot verify the driver mode. Matching slice QPs establish only the
coded luma QP. For a separate [HEVC fixed-QP trial](../../../../../docs/tessera/astra20-cqp-roi.md),
leave `EFFECTCRAFT_HW_RATE` unset and use the host's `-cqp` selector. The host
checks actual probe and movie slice headers. For NVENC the fixed-QP
command explicitly disables spatial and temporal AQ alongside lookahead.
An NVENC `roi` trial is refused. The pipe has no per-picture map or
independent regional QP evidence. A client requiring per-picture controls
must declare them at open. The bridge returns a job-scoped `unsupported`
for any `roi`, `qp_map` or `picture_qp` field in `encode.open`, including
empty or null values. This happens before encoder startup and also applies
when the scalar HEVC QP or bitrate would otherwise be valid. If any of
these fields arrive on a planar, surface, repeated surface or patched
surface input, the bridge returns `unsupported` with the job and exact
input frame index before reading or reusing the picture. The job ends
without a packet acknowledgement. Cancel and close remain available.
No scalar fallback is allowed after submission. Other unknown frame fields
remain protocol errors.

Each hello encode entry and the opened reply carry the same optional
`picture_capabilities_v1` object. Its fields describe input transport only.
Each has `status` equal to `supported` or `refused`. A refusal includes a
machine-readable `reason`, also returned as `picture_refusal_v1` on the
corresponding unsupported request. Older hosts can keep using the existing
`repeat_surface`, `planar_repeat_v1` and `surface_patch_v1` flags.

* `repeat_surface` requires the immediately preceding validated surface.
  `planar_repeat` also permits the packed result of a planar submission.
* `surface_patch` accepts changed byte spans against a previous surface.
  That input optimization carries no quality instructions. AMF and QSV
  allow both extensions. Other pipes report `transport_unavailable`, and
  held movie jobs report `immutable_anchor`. A supported operation still
  needs a previous movie input (`missing_predecessor`). Repeating packed
  planar bytes preserves their origin, so a subsequent patch requires a
  fresh surface first (`surface_required`).
* `roi`, `qp_map` and `picture_qp` always report `no_regional_readback`.
  No driver setting or effect is inferred from the receipt.

On NVENC, AMF, QSV and VAAPI the host also rejects non-null ROI, QP map
and picture QP claims on an accepted open, packet batch, individual packet
or final drain receipt. A packet may belong to an earlier input than its
acknowledgement, so neither its position in a batch nor the input index
can certify a regional effect. Ordinary fixed-QP probe samples still
require independent validation of the coded slice headers.

For experimental HEVC target quality, keep the trusted `EFFECTCRAFT_HW_FFMPEG`
setting above. Leave `EFFECTCRAFT_HW_RATE`, `EFFECTCRAFT_HW_BFRAMES` and
`EFFECTCRAFT_NVENC_TRIAL` unset. The host pins the provider. Example render options
for a Main10 project are

```text
--video-helper nvenc-cq=/absolute/path/to/hwencode-provider --format hevc --profile main10 --rate-control quality --video-quality 70 --keyint 60
```

The host uses the project HEVC curve as an uncalibrated starting target for VBR
and requests a peak of 2.5 times the estimated average rate, rounded up. It sends
no average target. The output may vary in QP. The existing frame count and 5%
video size checks still gate publication. Static titles may undershoot, noisy
footage may overshoot, and a late miss aborts the job.

This mode needs the [tpad filter](https://ffmpeg.org/ffmpeg-filters.html#tpad).
Four sequential encoder sessions compare two targets at the same peak. Each
receives one textured raw picture expanded into eleven before encoding. The
first three slice lengths must repeat exactly for each target, including the
retained session, with more total bytes at the lower target number. Discard
the probe and require a fresh IDR at movie frame zero. See the
[wire checks](../../../../../docs/video-helper-protocol.md). A flat or unstable
response declines the route. Four process starts can dominate short jobs.
Visual equivalence, actual peak enforcement and export throughput are unmeasured.

The independent candidate planner in `vendor.rs` targets VBR quality
with positive CQ values. Zero would select automatic quality. Its I/P
candidate caps lookahead at 31 and below the group length, with spatial
AQ alone at higher effort. These candidates do not configure this process
provider or establish driver support.

A successful default startup writes eleven black frames and checks the first
three packets, including a forced IDR on the third. The helper examines ready
packets between writes and during blocked writes. Invalid early output can
stop the probe before the remaining pictures cross the pipe. Empty queues
during startup are normal. After the last write, the helper waits for any
outstanding checks under the same deadline. The reader also reports a
parser failure or premature EOF independently of the packet queue. This
can stop a blocked write even after the last required check. Remaining
packets stay in order for validation and discard as output arrives.
Require another IDR at movie frame zero, a single I-IDR or
P slice per picture, matching frame timing and stable in-band parameter sets.
For HEVC the helper extracts the profile, compatibility, constraints, tier,
level and depth from the SPS and puts VPS/SPS/PPS in hvcC. It accepts one
layer and one temporal level with no reordering. The host validates the full
configuration before input. An open refusal permits host fallback. Failures
after submission abort the export. The helper never selects software.

During open, a nested encoder I/O timeout or an observed Unix signal exit
ends the one-job helper so the host counts the failure against that device.
The exit check happens before cleanup. If a pipe closes first, the helper
rechecks exit status for up to 10 ms within the same deadline. An ordinary
exit code, including a
negative Windows return code, cannot establish a crash. A broken pipe or
resource error is retryable. Invalid settings and rejected packet evidence
still use the short-lived unsupported result.

For the generic opt-in VBR experiment, set `EFFECTCRAFT_HW_BFRAMES=1`.
For [tuned AMF or QSV](../../../../../docs/tessera/amf-qsv.md), leave it
unset and use the `b1-` preset prefix. For NVENC, select
`--video-helper nvenc-b1-default-vbr=ABSOLUTE_PATH` with a bitrate,
a key interval of at least three and no separate NVENC trial.
NVENC keeps its default preset and requests one B picture with lookahead
disabled. These named trials return
four complete length-prefixed probe samples with signed timing for
independent host validation. A moving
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

## NVENC final still trial

For an intro that settles on a title or end card, use the trusted provider
setup above. Set `EFFECTCRAFT_RQ_RENDERER=cpu`, leave `EFFECTCRAFT_NVENC_TRIAL`
unset and select VBR without B pictures. Example render options are

```text
--video-helper nvenc-tail-probe=/absolute/path/to/hwencode-provider --format hevc --profile main10 --rate-control bitrate --bitrate 16000 --keyint 60
```

The renderer must already have selected CPU with strict footage and without
per-frame timing. From the last frame, the host counts up to 600 consecutive
matching render keys, stopping at any change or uncertainty. Fewer than two
or an expired startup budget declines the attempt. The trial accepts H.264
High 8-bit or HEVC Main 8-bit or Main10 within the usual limited-range
4:2:0 restrictions and requires a key interval of at least two.

The installed encoder needs CUDA upload on device zero and support for
finite clone padding of those surfaces. The filter expands one black input
to eleven probe pictures. The helper then writes the whole moving intro
and the first picture of the final still before closing the raw pipe.
It requests exactly the remaining copies after upload. Every movie frame
still goes through the submission and packet checks. A retained-surface
reference must name the previous frame. Fresh submissions must match
the anchor exactly. For planar input the helper compares Y, U and V in
blocks with up to 64 KiB of additional scratch. A later mismatch, missing
packet or excess output aborts the movie. Try another configured adapter
only on refusal before movie input.

With 18 moving and 282 static frames this plans 20 raw picture writes
including the probe, versus 311 for an ordinary black probe and movie.
Both encode 311 pictures. This is pipe arithmetic only. Output bytes can
change. CUDA compatibility, actual transfers, quality and speed are unmeasured.

## NVENC rate-control experiments

For an automatic trial, leave `EFFECTCRAFT_NVENC_TRIAL` unset and use the
trusted executable configuration above. Example render options are

```text
--video-helper nvenc-auto=/absolute/path/to/hwencode-provider --format hevc --profile main10 --rate-control bitrate --bitrate 16000 --keyint 60
```

The host estimates a class once per export from enabled top-level layers
that overlap the render span. The same selection covers the entire movie.
It preserves bitrate, profile, depth, key interval and frame timing. It
requires VBR with no B pictures and a key interval of at least seven.
Output bytes can change. There is no pixel analysis or driver readback.

| Scene estimate | Candidate | Earliest eligible movie length |
| --- | --- | --- |
| Unchanging text, shape or still spanning the render | Temporal AQ | 240 frames |
| Animated graphics or layers entering or leaving the span | Lookahead 2 | 480 frames |
| Video or image sequence | Lookahead 3, reduced to 2 at 8,294,400 luma bytes or more | 480 frames |
| Persistent detail with motion | Temporal AQ and lookahead 2 | 600 frames |
| Flat, short, or uncertain including nested, 3D and effect-heavy scenes | Control | Any nonempty movie |

These cutoffs limit the planned comparison pictures to one quarter of the
movie length. A short job still opens a control. The host records the scene
estimate, selected trial and validated observation in the encoder description.
A clean unsupported response or cached refusal for a multi-session automatic
trial permits one fresh control before movie input. That attempt shares the
original host deadline and needs its own full control receipt. A stopped
helper, failed receipt or interrupted export cannot take this retry.
An accepted fallback identifies the refused trial. Other configured providers
retain their normal order if this route declines.

For a manual trial on Linux or Windows use `nvenc-probe` and set
`EFFECTCRAFT_NVENC_TRIAL` in the provider environment. Unset it for the
ordinary probe with black preroll. Other providers ignore this variable. Request VBR,
no B pictures, no fixed QP and a key interval of at least seven. The regular format, device,
rate, exchange and IDR checks still apply.

| Value | Request | Sequential sessions including the movie |
| --- | --- | --- |
| `control` | Same trial settings with both AQ modes and lookahead off | 1 |
| `lookahead` | Two frames of rate-control lookahead | 8 |
| `lookahead3` | Three frames of rate-control lookahead | 8 |
| `temporal-lookahead` | Temporal AQ and two frames of lookahead | 10 |
| `spatial` | Spatial adaptive quantization alone | 4 |
| `temporal` | Temporal adaptive quantization alone | 4 |

Use the same trusted executable, GPU, driver and input for every arm. All
arms of the three-frame experiment request eight frames of delay. Other
experiments request seven. All use P4, twelve surfaces and disabled adaptive
scene cuts within the same eight-frame delivery allowance.
The trial disables HEVC split encoding. Older installations lacking the switch
may refuse. A `split` request fails explicitly. AVC cannot use it, and this
bridge requires one slice and cannot establish parallel engine use for HEVC.

Every session submits 15 disposable pictures of a textured background and
a moving edge. The same input allocation is reset between sessions after
drain. Encoder state, packet order and headers are independent. A forced IDR
at index six bounds the seven checked pictures. If the first control and
treatment lengths are identical, the trial stops after those two sessions.
Before accepting real input, compare the coded slice lengths for two controls
and two treatments including the retained encoder. Refuse identical arms,
unstable lengths, missing packets or late output. Ignore non-picture data
such as parameter sets, filler and SEI when comparing lengths. For lookahead,
two more pairs of sessions change only input from index three onward
(index four for depth three). Each alternate trace must repeat. The
lookahead-off control must preserve every length before that input.
The treatment must preserve index zero and change index one. For joint
tuning the lookahead-off arm keeps temporal AQ enabled. Two additional
AQ-off sessions at unchanged lookahead must agree with each other and
differ from the joint result. Only then can the bridge report
`independent_aq_and_future_slice_changes`. Reject
extra IDRs in the seven checked pictures in every arm. The receipt reports
this input distance as `observed_future_distance` only for lookahead.
It cannot establish the driver's internal queue depth. All opens and disposable drains share the
existing 15-second deadline. The live encoder still owes an IDR at movie zero.

Read the optional `nvenc_trial` object in the provider's `encode.opened`
response. The host matches it to the launch setting before accepting input.
An ignored, unsolicited or different trial declines without charging a
device crash. A legacy six-session lookahead cannot pass this check.
The job description reports the requested experiment and its limited
observation. The ordinary three-packet and reordered four-packet paths
remain separate.
The observation is limited to a repeatable response on probe input. The
driver can still substitute another setting or behave differently later.
Equal-length output can reject a real effect. Record refusals separately
from hardware results, including when the host subsequently uses software.

For promotion, compare `control`, the original unset path and each treatment
at four or more overlapping bitrate points. Require independent full decode,
seek, timing and colour checks, no worse per-scene BD-rate on decoded luma,
chroma and perceptual quality, and no worst-frame regression. Include probe
time and peak memory. Static titles, cards and short demos can lose to startup,
moving footage can benefit, heavy composites can hide changes, and 4K Main10
can exhaust surface memory. Keep odd dimensions and alpha as refusal controls.
No hardware quality or speed result is established by these probes.

## Linux VAAPI upload queue trial

With the VAAPI setup above and B frames disabled, set
`EFFECTCRAFT_VAAPI_ASYNC=1`, `2` or `4` to request that many concurrent
encoder operations. Other providers ignore the setting. Leaving it unset
preserves the original depth of one and 16 extra upload frames. The trial
requests depth plus two extra upload frames. It declines a request over
128 MiB of extra visible payload before starting the encoder. At 3840×2160,
depth four fits NV12 and exceeds the budget for P010 LE. Use depth two for
Main 10 at that size. The budget excludes the filter's own frames, alignment,
driver allocations and codec references. The existing eight-frame packet
delay, exchange layout, rate control and IDR checks stay in force.

Compare unset with 1 to isolate pool sizing. Then compare 1 with 2 and 4
at the same profile, rate and [Intel power setting](../../../../../docs/tessera/intel-low-power.md).
Run separate pairs for standard and low power. An explicit Intel trial still
requires bitrate control. The device must accept the exact profile and surface
in a live probe. An unsupported combination cannot switch depth or power
inside the helper. Inspect `requested_vaapi` in the raw `encode.opened` reply
for the requested depth, extra frames, visible bytes and surface. Driver
support for asynchronous buffer synchronization is required for overlap.
The receipt cannot confirm concurrency, power use or physical memory savings.

## Windows D3D12 Video Encode trial (H101)

Use a trusted Windows installation with the D3D12VA encoders, hardware upload,
tee, framecrc and raw H.264/HEVC muxers. Set `EFFECTCRAFT_HW_FFMPEG` to the
absolute drive path of ffmpeg.exe. The host pins the provider for these
explicit selectors. Output bytes may change.

* `d3d12va-probe` requires bitrate and a matching live forced-IDR probe.
  Select `EFFECTCRAFT_HW_RATE=vbr` (default) or `cbr`.
* `d3d12va-intent` uses the existing guarded rate plan.
* `d3d12va-cqp` requires HEVC and the existing fixed-QP guard. Leave
  `EFFECTCRAFT_HW_RATE` unset. The host checks probe and movie slices.

Use zero B pictures. The supported requests are High NV12, Main NV12 and
Main10 P010, limited BT.709. The helper uploads CPU pictures to adapter
index zero. It cannot identify the adapter by LUID, share a renderer
texture, read back driver RC, or substitute QVBR for NVENC target quality.
An unsupported encoder or rejected session must decline. The host reports
unverified hardware execution and excludes this provider from automatic
selection. A successful export alone cannot qualify a replacement.
