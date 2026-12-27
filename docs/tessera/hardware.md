# Hardware video helpers

## Requiring a hardware API for a single CLI export

For an H.264 or HEVC bitrate movie, add `--require-hardware` to a render
with a trusted live probe such as `--video-helper qsv-probe=/absolute/path/to/helper`.
Every candidate must use a named probe. The host tries them in order.
If none opens, or the first input fails before dispatch, the job fails
and leaves any previous movie intact. Without this flag, explicit helpers
retain their usual pre-input software fallback. GPU compositing is independent.

This requires the API, not a performance or quality result. A process bridge
can verify probe packets without confirming physical engine use. Check the
encoder receipt for that distinction. Auto still requires installed calibration.

## Automatic selection for native sessions

The desktop app, CLI and native automation sessions look for the bundled
`effectcraft-helper-video` executable in the application’s `helpers`
directory or macOS `Contents/Helpers`. Windows uses the `.exe` suffix.
With a matching local calibration, ordinary bitrate H.264 and HEVC exports
try a live probe by default. Set `EFFECTCRAFT_AUTO_HARDWARE=0` to stay on
software. Explicit CLI providers override automatic selection. Browser
exports, private timelines, other codecs and the standalone file exporter
retain their existing paths. No helper is downloaded. Discovery cannot
read a project-specified program or search PATH.

The installer must place a regular `effectcraft-hardware-v1.json` file
next to the installed helper. Limit it to 256 KiB. Supply an array of
one to five objects in preference order, with each API listed once.

- `api` is one of `VideoToolbox`, `nvenc`, `amf`, `qsv` or `vaapi`.
  The last four use the bundled `hwencode-provider` installed under the
  helper name and the adjacent `ffmpeg` or `ffmpeg.exe`. For Linux QSV
  and VAAPI, `render_node` can supply the numeric suffix of the calibrated
  DRM render node. The provider checks its vendor before opening.
  Recalibrate Linux QSV and VAAPI after installing this change. The host
  checks that the character device matches sysfs and includes the PCI slot,
  device and subsystem IDs, revision, bound kernel driver and kernel release
  in the key. A missing or unreadable identity prevents automatic and paired
  admission. Explicit probes remain available without a calibration key.
  Userspace driver updates still require a new operator generation.
- `generation` identifies the machine, driver, host build, render path
  and tested workload. During calibration set `EFFECTCRAFT_HW_PAIR_GENERATION`
  to this value. Run `hardware_export --probe` on the final installation
  with the same encoder path, driver revision, node and controls. Use the
  emitted hex `calibration_key` for each tested request. The installed
  generation supplies the default at runtime. A conflicting override
  invalidates the table.
- `quality` holds one to 256 measured objects in the same format as the
  [pair quality evidence](#admit-a-measured-pair-for-independent-exports).
  Use the key for the requested bitrate, depth, geometry, timing and frame
  count. Require a matching four-point curve against patched software,
  worst-scene BD-rate at most +2% on each plane and VMAF, at least 1.5× median
  throughput and successful independent decode and metadata checks.
  Never infer these results from a provider name or a packet probe.
  Use [`software-bd --hw-table`](hw-table.md) to produce the file from decoded
  pictures and raw timings instead of typing the numbers.

An absent or malformed table prevents helper launch. After hello, a changed
installation, advertised device or encode request declines before the live
open. Successful selection reports installed calibration and the live probe.
Unsupported quality modes stay on the original software settings. Each
movie still uses one encoder through drain. The pair gate is separate.

**Unmeasured.** No device calibration ships with this source change. A local
installation must qualify before selection can succeed. The installer must
regenerate the evidence when a driver or workload changes without changing
the advertised device information. The bridge can report a generic driver
name. Its receipt cannot independently detect every external driver update.

## Hypothesis before implementation

For one requested H.264 High or HEVC Main or Main10 movie, a second explicitly trusted helper
may be available when the first cannot open the exact job. Trying them in operator
order before input could avoid a software fallback. The best case saves the
difference between that software export and the accepted export, less all startup
costs. A healthy first choice gains nothing. A series of refusals costs extra time.
There is no measured speedup, quality equivalence or evidence of independent
engines. The ordinary exporter stays on software.

## Failure cases

A path or API name proves no capability. Two API names can share a physical
engine. A usable device must advertise the requested capability in one entry,
accept the unchanged request and confirm hardware on the opened session.
The host must validate codec records and reordering before committing. A wrong
API, ambiguous device, refused session, crash, timeout or bad record may advance
to the next explicit path only during startup. Bound startup across attempts,
isolate crash accounting and discard each failed exchange. Cancellation stops
selection. If none qualify, report the reason and use the original software
settings. Keep the VT quality experiment exclusive to VT with exact readback.
Never translate that point into another vendor's scale.

After selection, one session owns every picture, timestamp, rate decision and
drain. A first-submit failure can already mean the helper consumed input.
Any such failure must abort and preserve the old destination. Never splice
streams, infer concurrency from slot count or substitute cached packets.

## Device-only input

The exchange protocol accepts host bytes. A negotiated NV12 or P010LE
layout, including a lease on a mapped readback, cannot identify the render
device or signal completion of a device import. An operator can set
`EFFECTCRAFT_HW_REQUIRE_DEVICE_SURFACE=1` to exclude host-byte helpers.
All current helpers then decline before launch. The ordinary software
fallback policy still applies and the refusal is reported. This switch
does not enable zero-copy encoding.

## Process bridge concurrency

By default the named NVENC, AMF, QSV, VAAPI and MF process bridges share one
nonblocking reservation per host process. Their API names cannot establish
independent hardware capacity. A competing export can complete discovery
but declines before exchange reservation and the live `encode.open` probe.
Contention does not charge a crash or cache an unsupported configuration.
Successful drain or cancellation releases the reservation after close.
On forced termination a delayed reaper retains it until the helper exits.
Separate host processes and other applications can still contend. VT has
[its own scheduling policy](vt-scheduling.md).

This is an unmeasured concurrency limit. Compare a single export with
concurrent pairs at identical settings, including fallback CPU work. Do
not enable segment parallelism without higher total throughput than the
best single session and independent verification of every segment.

### Measure two independent exports

Use the native `hardware_export` example on a machine with both operator-installed
providers. Supply an existing project, composition name, bitrate and a fresh
directory. Reserve space for twenty full MP4 files. The trial keeps the files
for independent decoding and quality checks. Use a short representative
composition first. Both processes inherit the same bridge environment.

```text
hardware_export --pair nvenc-probe=/absolute/path/to/bridge qsv-probe=/absolute/path/to/bridge project.ec Comp hevc 15000 new-trial
```

Five rounds alternate the solo and concurrent arms and the provider order.
Each export runs in a fresh process. A single `--probe` run uses the same
arguments as the ordinary example with a named probe selector replacing
the helper path. Each receipt includes the process decoder delta per output,
seek count and helper evidence. The `encoder_report` field retains the full
render log label, including queue wait times and adaptive depth samples.
The `encoder` comparison field excludes those volatile queue measurements
while retaining the AMF/QSV input count or VT queue policy and depth cap.
The quality sweep still requires identical movie hashes within each arm.
Compare the solo ratios first. Extra layers
or retiming can legitimately produce more than one decoder input per output.

Each round compares two movies against twice the faster single render call.
The trial hashes the project file before starting and after each round. It
compares provider evidence in command order, even when launch order reverses.
Each movie row includes `file_sha256` for joining a later quality measurement
to the actual output. Compute those joins before trusting the timing. The
hashes run outside the export timers. Different movie hashes can be valid.
The project hash does not cover external footage, fonts or other dependencies.
Keep those fixed separately. A changed project, encoder choice, renderer,
probe or frame count invalidates the five-round summary.

The pair wall includes both process launches and project loads, so the ratio
is conservative. The two render calls must overlap. Software fallback, cached
frames, missing probe evidence and differing frame counts disqualify the run.
The native Mac session lock stays in force. A busy second VT session can
therefore decline this experiment.

A median below 1.20× keeps the provider pair exclusive on this machine
and profile. The summary reports `minimum_pair_speedup` and
`throughput_gate_passed`. Passing qualifies the timing evidence alone.
Check source identity, actual
engine use, device overlap, output timing, decoded quality, rate, memory and
thermal stability before considering any production concurrency change.
The example cannot prove that a driver ran two engines, and never changes
session admission or authorizes segment parallelism.

### Screen a heterogeneous batch

Use the native example on a dedicated machine with one to three explicit
hardware probes. Lane zero uses the built-in software encoder. Subsequent
lanes follow argument order. Keep the project, external media, fonts,
helper builds and driver settings fixed. All children inherit the same
environment, including any Linux render node selection.

```sh
hardware_export --fleet project.ec Comp hevc 15000 new-fleet \
  qsv-probe=/absolute/path/to/bridge nvenc-probe=/absolute/path/to/bridge
```

To compare software with the installed Auto route, replace the entire
probe list with `auto`. A software fallback on the Auto lane aborts the
trial. Use the [installed replay](../../bench/export-pair/hardware_corpus.md)
to verify the selected calibration and scored bytes. Auto child processes
include their helper and table hashing in batch wall. Only the parent’s
project and movie hashing happens outside the batch clocks.

Allow space for 120 to 200 movies per scene. Each of five rounds runs
eight identical full exports serially on **each** provider and another
eight across the fleet. Each lane gets one job, then takes another when
free. A slow last job counts against the fleet. The serial order rotates
and the fleet alternates between first and last. The clocks include
launch, project load and process exit.
Fresh processes can still share warm OS caches.

Keep stdout as JSON lines. Match each movie to its receipt by `run`.
Divide the fastest serial batch wall in each round by the fleet wall.
A median below 1.20× kills the candidate. The overlap check requires
summed render calls to exceed fleet wall. This shows some concurrency
and cannot establish separate physical engines. Inspect device telemetry
and independently decode and score every output, since encoders can
change bytes and quality. A passing timing result grants no admission.

Repeat separately for demo, title, cards, moving, footage and heavy, then
cards4k, moving4k and footage4k from the [hardware corpus](../../bench/export-pair/hardware_corpus.md).
Report losses per scene. This measures independent cold-process movie
batch throughput only. Single-movie latency, concurrent sessions on one
provider, iterative reuse, cuts-only passthrough and PNG remain untested.

### Admit a measured pair for independent exports

**Unmeasured on hardware.** The host can admit two independent movies already
scheduled concurrently in one process. It tries the configured adapters in
order, so put the faster solo provider first. A busy provider declines before
the live probe and allows the next adapter to try. No movie is split and
no additional render workers start. The existing VT process and machine
locks still apply. Two VT sessions cannot qualify. MF stays exclusive.

1. Set `EFFECTCRAFT_HW_PAIR_GENERATION` to a local identifier for the host
   build, driver stack, physical devices, rendering path and tested workload.
   Change it when any of those change. Run the trial above with
   `EFFECTCRAFT_HW_PAIR_V1` unset. The last JSON line includes `pair_trial`.
   Its two hex `keys` follow the command order. Each of five `seconds` rows
   contains solo A, solo B, concurrent A, concurrent B and enclosing wall.
   Keys also depend on helper installation, settings, advertised device,
   wire request and movie frame count. Missing or equal keys produce a null `pair_trial` while retaining raw timing.
2. On the same machine confirm simultaneous work on distinct physical
   engines with device telemetry. Add `physical_engines` to `pair_trial` as
   an ordered array of two distinct local identifiers. Two API names alone
   are insufficient. On Linux the host also refuses a second QSV or
   VAAPI session when both render nodes resolve to the same sysfs device,
   even with distinct labels and a passing throughput trial. This local
   check cannot prove that different devices have independent engines.
   Where the host lacks a DRM identity it reserves the provider API as
   a whole. Different settings or helper paths for the same API cannot
   demonstrate separate devices. This also excludes same-API multi-GPU
   pairs without device evidence.
   It does not coordinate separate processes. Reject thermal, memory or
   worst-frame regressions.
3. Add a `quality` array in the same order. Each object needs its matching
   `key`, minimum measured RD `points` per scene (at least four),
   `worst_scene_bd_pct_yuv` (three numbers, one worst BD-rate percentage
   per plane, each at most +2), `worst_scene_bd_pct_vmaf` (worst scene
   BD-rate at matched VMAF, at most +2%), `median_speed_vs_patched_sw` (at least 1.5)
   and `independent_decode_and_metadata_passed` (true only after checking
   decoded pictures, colour, timestamps, seek and drain). Compare both
   providers to patched software on the same pre-encode source frames.
4. Supply the completed `pair_trial` object as inline JSON in
   `EFFECTCRAFT_HW_PAIR_V1` to the host using the same generation and
   explicit bitrate probe adapters. The operator supplies the physical and
   quality evidence. The host checks the reported limits and recomputes
   whether concurrent calls overlapped in all five rounds and delivered
   at least 1.20× throughput in three or more. Each ratio divides twice
   the faster solo duration by the enclosing pair wall. The host still
   validates each live open.
   Missing, malformed or unmatched evidence keeps exclusive admission.
   Remove the variable to disable the experiment.

This profile is trusted local configuration. It cannot establish physical
identity or verify measurements independently. Its scope is the calibrated
workload, with no automatic detection of changes to source content.

## Kill criteria

Reject the change if a helper starts without opt-in, a changed request is
accepted, a failed provider blocks an unrelated one, cancellation retries,
a rejected job receives a frame, or a post-submit error can publish a partial
movie. Withhold promotion without independent decode and seek, exact input
plane comparisons, matched-byte rate sweeps including worst-frame and chroma
loss, colour and timing checks, fault injection and end-to-end time and memory
measurements including the helper. The earlier virtual Mac trial saw files at
14.8–21.0% of software size and proxy PSNR losses up to 4.591 dB. Its faster
wall times cannot establish matched quality. See [the rate study](../vt-rate.md).

## Operator interface

The native CLI now accepts repeated `--video-helper API=ABSOLUTE_PATH` options
on a single `render --out` invocation. Specify one to five trusted executables.
Their order is the preference order. Each path is passed directly to the OS
with `--effectcraft-helper`. There is no shell, automatic search, project
setting, bridge, queue or MCP entry point for this option. A helper is an
executable running with the operator's privileges. Only use trusted binaries.

For example, with two separately supplied Linux adapters installed at these paths,

```text
effectcraft-cli render shot.ecproj --comp Main --out movie.mp4 --format hevc --bitrate 15000 --video-helper nvenc=/opt/video/nvenc --video-helper vaapi=/opt/video/vaapi --json
```

The device API must match the following wire name, ignoring ASCII case.

| CLI value | Device API | Implementation available here |
| --- | --- | --- |
| `vt` or `videotoolbox` | `VideoToolbox` | Standalone macOS prototype in `helpers/videotoolbox` |
| `nvenc` | `nvenc` | Linux and Windows H.264 and HEVC via an operator-installed encoder |
| `amf` | `amf` | Linux and Windows H.264 and HEVC via an operator-installed encoder |
| `qsv` | `qsv` | Linux and Windows H.264 and HEVC via an operator-installed encoder |
| `vaapi` | `vaapi` | Linux H.264 and HEVC via an operator-installed encoder |

The [Windows bridge](full-windows.md) and [Linux bridge](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md)
require a trusted external encoder with a hardware-only implementation.
With plain API names each selects one API per launch environment. The example
above requires separate HEVC adapters. The live bitrate probe below can bind
a different API on each launch of the same bridge. No provider executable ships with the application. The Mac
[calibration table](proc-vt-intent.md) is a separate, exclusive mode.
Adapters must speak its v1 protocol, report only actual prepared hardware
sessions, and refuse settings they cannot apply exactly. They receive a private
exchange file and video requests. The protocol does not send the project or
destination paths. The helper's statement of hardware use is trusted. V1 cannot
independently verify the physical device, applied bitrate or reconstructed pixels.

The default 30-second startup budget is divided among remaining eligible
paths at each attempt. Unused time carries forward. Child cleanup has its own
bounded wait. OS process creation and blocking filesystem calls can take longer.
Each attempt gets a fresh process and exchange, at most two input slots and
256 MiB of exchange regions including drain. Crash accounting is keyed by
executable path and, for a bridge bound by the host, the chosen API. A clean device refusal can advance to another matching device
on the same helper. Invalid replies or headers discard that process. Only the
selected job reaches the movie writer. It has no access to the list of alternatives.

The host preserves codec, profile, dimensions, rational frame rate, key interval,
bitrate and limited Rec. 709 4:2:0 input. Main10 requires an explicit ten-bit
capability. Even dimensions are required and explicit HEVC levels stay on
software. [Guarded rate translation](full-intent.md) enables HEVC quality
requests with a separate opt-in or an exact calibrated table. An explicit
`--vt-quality-permille 800`, for example, skips every non-VT executable. It
sends zero bitrate and the quality point to VT. The helper reads back the
prepared property and the transport requires the exact point and hardware
confirmation. The software bitrate remains unchanged. A coarse or missing
readback disqualifies the session.

Read `rendered[].timing.encoder` in JSON or the encoder entry in the timing
summary. It identifies the selected API and device ordinal as helper-reported,
records earlier refusals or explains software fallback. Successful completion
alone says nothing about hardware use. The host integration scenarios use
synthetic replies and software pictures. This revision has no build, runtime,
hardware, quality or performance results.

## Live bitrate probes

Append `-probe` to each hardware API to require evidence for the actual bitrate
job. A plain API entry still accepts a legacy v1 helper. Use only probe entries
to require this evidence throughout the ladder. For example, on Linux with a
trusted bridge and an accessible Intel render node, try the following.

```sh
EFFECTCRAFT_HW_FFMPEG=/opt/video/ffmpeg EFFECTCRAFT_HW_RENDER_NODE=/dev/dri/renderD128 \
effectcraft-cli render shot.ecproj --comp Main --out movie.mp4 --format hevc --bitrate 15000 \
  --video-helper nvenc-probe=/opt/video/hwencode-provider \
  --video-helper qsv-probe=/opt/video/hwencode-provider \
  --video-helper vaapi-probe=/opt/video/hwencode-provider --json
```

The host sets `EFFECTCRAFT_HW_PROVIDER` in each bridge child. The render node
and trusted FFmpeg installation retain the [bridge installation requirements](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md).
No executable or GPU is discovered by scanning. The first accepted session wins.
Unused candidates are untested. The host does not cache success across exports.

| Probe | Required evidence | Limit of the receipt |
| --- | --- | --- |
| `nvenc-probe`, `amf-probe` | Named hardware-only encoder, validated packets through the second IDR in the same process | NVENC GPU zero or AMF default requested |
| `qsv-probe`, `vaapi-probe` | Same packet trial with hardware upload and explicit device selection | QSV hardware device requested, VAAPI Linux only |
| `vaapi-hold-probe` | Live VAAPI probe, one input for preroll, matching queue and exact movie length | Linux only, one static CPU picture, 2–600 frames |
| `vt-probe` | Exact VT rate-v1 trial, prepared hardware and settings reported by helper, final sample totals | macOS helper and driver readback trusted |

Bridge `encode.opened` includes a `live_probe` object with `kind=forced_idr`,
codec, width, height, rational rate, key interval and checked packet count.
The host checks it against the job, including the separate profile, depth and
rate fields. The count excludes frames still buffered. Missing evidence, a
software response, bad headers or an incompatible capability allows the next
candidate before input. The strict path supports bitrate only. Keep raw VT
quality and calibrated experiments separate.

A bridge can check packets without querying which implementation produced
them. Its receipt says **hardware execution unverified**, even on a successful
live trial. A built-in fallback names the refused attempts. Inspect
`rendered[].timing.encoder` before counting any hardware result. Changing
encoders can change bytes and quality. No hardware throughput, quality or
physical device result follows from the software stand-in tests.

### One VAAPI upload for a held movie

For a still title or a single static card on Linux, place
`--video-helper vaapi-hold-probe=/opt/video/hwencode-provider` before
`--video-helper vaapi-probe=/opt/video/hwencode-provider`. Use the same
trusted FFmpeg installation and render node for both. This is a bitrate
probe with zero B pictures. It accepts H.264 High or HEVC Main at 8 bits
and HEVC Main 10. Keep fixed-QP and low-power trials separate.

The first candidate needs a settled CPU renderer, strict footage handling,
no individual frame timings and the same known picture key across all
2–600 frames. A changed key or a missed startup budget declines the trial.
The helper requests a finite loop of the first uploaded black picture to
supply the eleven probe pictures. The host requires the same three checked
packets and eight-picture delay, a matching upload queue, and the exact
movie length in `requested_vaapi.hold_frames`.

After the first real picture, the helper closes the encoder pipe. The
[tpad filter](https://ffmpeg.org/ffmpeg-filters.html#tpad) requests copies
of the last uploaded picture for the remaining movie frames. The host still
submits each frame. Fresh NV12 and P010 LE surfaces must match the first
picture byte for byte, including the low bits of each ten-bit sample. The
comparison reads up to 64 KiB at a time. Planar submissions use a second
packed picture. With `EFFECTCRAFT_RETAIN_SURFACE=1`, a valid reference to the
same immutable surface also avoids the exchange write and comparison.
A changed submission, wrong frame count or failed drain ends the export.

For 120 UHD Main 10 frames the modeled raw movie pipe input falls from
2,985,984,000 bytes to 24,883,200 bytes. Probe inputs are counted separately.
The encoder still codes 120 pictures. Compare wall time through mux and
drain against `vaapi-probe`, with identical retention settings, checking the
first and last decoded pictures, GOP boundaries, colour and duration.
Hardware compatibility, quality and speed remain unmeasured.
