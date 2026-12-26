# Explicit hardware video helpers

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
Each selects one API per launch environment. The example above requires separate
HEVC adapters. No provider executable ships with the application. The Mac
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
executable path. A clean device refusal can advance to another matching device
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
