# Hardware video export experiment

**Off by default and unmeasured on this revision.** Only a native host that explicitly constructs
`HardwareExporter` chooses a helper. The headless `hardware_export` example takes the executable
path from its operator. No desktop setting, saved project, environment override, CLI render flag
or automatic discovery enables this. The standard `FileExporter` and browser path use software.
The host never gives the child a project path or output path.

## What reaches an encoder

| Component | Included source | Scope |
| --- | --- | --- |
| `crates/export/src/hardware.rs` | A single hardware job, typed planar inputs, packet and track checks | H.264 High or HEVC Main in MP4, progressive RGB, Rec. 709 limited, 8-bit 4:2:0 |
| `crates/host/src/hardware.rs` | Explicit command factory, negotiated mode, actual session report | No device search or installation |
| `crates/helper-host/src/video` | [Video protocol](video-helper-protocol.md), two exchange slots, delay and time limits | At most 256 MiB per exchange, including drain space. This excludes driver and child allocations |
| `helpers/videotoolbox` | Existing macOS helper, hardware required on each opened session | Bitrate or one explicit [quality point](vt-rate.md). No P010, alpha, ProRes or AV1 |
| `helpers/craft-hwencode` | Standalone policy library, mock encoder and probe program | Separate from the live wire. No vendor driver calls or automatic probing |

The hook opens before the first picture. An unavailable or incompatible helper permits a
disclosed software fallback using the original settings. The job rejects impossible RGBA
output. A matte-only job stays on software. Standard H.264 and HEVC output sizing applies
before negotiation, including cropping odd dimensions. A specific H.264 Speed or Quality
preset stays on software, as do HEVC Main 10, constant quality and explicit levels.
The VT quality experiment requires the exact point in the reply and a hardware acknowledgement.
Its accepted point replaces the bitrate in the execution report. The original bitrate is for
software fallback only.

The application submits the same immutable 8-bit planes used by the frame pipeline.
A held frame still receives a separate timestamp and submission. One serial encoder handles
the full movie. An explicit H.264 or HEVC request bypasses disk packet storage for the entire
export, including fallback. No external packet can seed a software export. The software
exporter keeps its continuous rate history. The host handles AAC, MP4 presentation edits,
drain and publication through the existing staged replacement path. Once submission starts,
a failure stops the movie. Cancellation never retries in software.

The validator checks parameter-set references, progressive profile and geometry, color
contradictions and picture boundaries. It accepts a restricted subset of slice layouts.
It does not reconstruct slices or prove fidelity. A coarse quality readback, unsupported
header, unexpected packet order, parameter drift, missing frames or a changed color
description disqualifies a run. See [the comparison procedure](vt-rate.md) for the
historical quality deficit and the unperformed equal-size screen.

## Standalone fleet policy

The source under `helpers/craft-hwencode` models full-plan capability matching, rate mapping,
adapter preference, explicit refusals, probe evidence, backoff, session state and ring credits.
The manifest models packaging checks. The synthetic probe exercises the mock backend only.
Its predictions and candidate capability tables are insufficient evidence of platform support.

| Backend | Policy model | Missing from this integration |
| --- | --- | --- |
| VideoToolbox | Plan validation and quality intent | Connection between fleet policy and the standalone VT helper. The live v1 helper uses explicit property readback |
| NVENC | Presets, rate modes, lookahead and adapter constraints | Driver binding, device verification and SDK licensing decision |
| AMF | Rate mapping and approximate CQP disclosure | Driver binding and applied-property readback |
| oneVPL | Target usage, low power and rate mappings | Intel session and device verification |
| VA-API | Render-node and rate-mode selection | Device access, binding and applied-mode verification |
| Mock | Synthetic packets and injected faults | Never evidence for throughput or quality |

## Build and distribution boundaries

The application keeps its existing pinned craft-video dependency and enables its
`hevc-decode` feature for the header parser. The media path already uses that feature.
Building the export crate alone may now compile more of the decoder. No driver binding
is linked into the application.

Both helper packages are separate Cargo workspaces, marked non-publishable and licensed
MIT OR Apache-2.0. The fleet package specifies Rust 1.95, serde and serde_json. The VT
package uses Rust 2024, serde_json and the existing macOS objc2 bindings for Core Foundation,
Core Media, Core Video and VideoToolbox (0.3.2 in its manifest). It requires a compatible
macOS SDK, system frameworks and hardware capable of the requested session. The existing
native boundary remains confined to its standalone vt.rs. No helper is bundled or signed.

Before distribution, review each resolved dependency, notices, platform terms, codec patent
obligations and vendor SDK terms. Process isolation supplies no license approval. Resolve
install-folder ownership and consent first. Packaging would require macOS signing,
entitlements and notarization, Windows binary signing, and Linux device access and sandbox
rules as applicable. No zero-copy surface import, user setting, consent flow, or release
artifact is supplied here.

## Opt-in host handoff measurement

`EFFECTCRAFT_HANDOFF_CENSUS=1` adds one best-effort `handoff` line on stderr after a successful
export through a dedicated file helper that acknowledged hardware. It cannot choose an encoder
or a compositor. A declined job, failed publication or incomplete receipt produces no sample.
Use the process ID and export number to distinguish overlapping jobs. Keep the normal timing
report to identify the renderer, applied encoder and rate. A helper acknowledgement alone
cannot prove device use. The headless example does not attach a GPU.

| Fields | Host observation |
| --- | --- |
| `open_ns` | Request, helper launch and negotiation, exchange setup and header acceptance |
| `starts`, `start_ns` | Accelerator calls returning pending planes, including render submission |
| `packed`, `packed_bytes`, `finish_ns` | Validated 8-bit staging results, logical unpadded Y/U/V payload and time spent finishing pending requests including failures |
| `converted`, `convert_ns` | Whole CPU conversions to encoder planes, including RGBA packing when supplied a float image |
| `patches`, `patch_ns` | Partial CPU picture updates including copying earlier planes |
| `submitted`, `plane_bytes`, `write_ns` | Submitted pictures, actual Y/U/V bytes and combined seek/write time for the three exchange planes |
| `send_ns` | Frame request serialization and control pipe write |
| `stalls`, `stall_ns` | Full credit waits during submission, excluding nested packet reads |
| `packets`, `packet_bytes`, `read_ns` | Returned samples, compressed payload and host allocation and retrieval time across polling, waits and drain |
| `drain_ns` | Final outstanding replies, flush and close, excluding nested packet reads |

Require `frames == submitted == packets` and `plane_bytes == submitted × width × height × 3 / 2`.
Each accepted packed picture carries that same payload. Held pictures can cause repeated
submissions without conversion. Auto compositor probes may produce pictures later discarded.
For a packed baseline, fix the GPU, require successful packed output, investigate any fallback,
CPU conversion or patch and verify the actual physical devices independently.

Busy intervals overlap one another and the existing stage times. Compare wall time separately.
Finishing a readback can include outstanding render work and host copies. The file counters
exclude exchange reservation, physical disk traffic, driver copies and helper-side NV12 packing.
Neither subtraction of these totals from wall time nor a device name establishes potential
savings. Compare instrumentation on and off before interpreting small differences.
