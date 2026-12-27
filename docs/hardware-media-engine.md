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
the full movie. By default, an external encoder request bypasses disk packet storage for
the entire export, including fallback. No external packet can seed a software export. The software
exporter keeps its continuous rate history. The host handles AAC, MP4 presentation edits,
drain and publication through the existing staged replacement path. Once submission starts,
a failure stops the movie. Cancellation never retries in software.

The validator checks parameter-set references, progressive profile and geometry, color
contradictions and picture boundaries. It accepts a restricted subset of slice layouts.
It does not reconstruct slices or prove fidelity. A coarse quality readback, unsupported
header, unexpected packet order, parameter drift, missing frames or a changed color
description disqualifies a run. See [the comparison procedure](vt-rate.md) for the
historical quality deficit and the unperformed equal-size screen.

## Repeated software fallback

Native helpers allow software history by default. Set `EFFECTCRAFT_FALLBACK_HISTORY=0`
before creating the exporter to disable it. An explicit value other than `1` disables it.
This does not create a disk cache.
The exporter still negotiates the requested session on every job. Only an open refusal
before rendering can enable the existing software video cache. A provider that opens
successfully cannot read or populate it, even if the first frame fails locally before
dispatch. Cancellation and uncertain writes never trigger cache replay.

Reuse across exports requires strict file exports with a configured disk cache. Even groups, staged
timelines, deferred readbacks and per-frame logs stay out. H.264 and bitrate-controlled
HEVC or AV1 require a complete matching built-in video history. A miss encodes that
whole video in software.

On Unix the file exporter allows larger, complete H.264 and bitrate-controlled
HEVC or AV1 MP4 histories by default for strict jobs with a disk cache.
Direct software exports and permitted helper refusals share these histories.
Set `EFFECTCRAFT_CONTINUOUS_SPILL=0` to keep only buffered histories or
`EFFECTCRAFT_CONTINUOUS_SPILL=1` to request streaming on other native
platforms. A configured helper must still decline at open and allow fallback
history. A successful helper continues to supply every packet.

On Unix, capture moves to a private file once the video payload exceeds the smaller
of 64 MiB and the job's cache budget. The disk cache must have room for capture,
publication and the output replacement. Other platforms retain ordinary buffered
capture. A refused cache write leaves the export running. The sealed entry is
limited to 1 GiB, 65,536 packets and 64 MiB per packet. The budget controls the
buffered prefix, not total process memory.

When a sealed entry exceeds that threshold, the reader validates the complete file
and then checks each packet again as it muxes. The export retains its previous
destination on cancellation or late validation failure. A successful replay reports
`streamed complete video from disk`. This path trades extra disk traffic on capture
and two reads on a hit for the chance to avoid rendering and encoding an unchanged
movie. No speedup has been measured.

Constant-quality HEVC and AV1 can also reuse independent groups. For example, an edit
in the last group can leave the earlier groups intact. The ordinary software cache checks
the encoder settings, sample description, frame keys and source records. The host still
handles audio, track setup and staged publication. The receipt retains the refusal and
distinguishes partial and complete cache hits.

On a strict constant-quality HEVC or AV1 fallback, the CPU exporter can reuse equal
groups of generated solids within the same movie, even without a disk cache. With
the replay controls unset, this proof runs automatically after an eligible open
refusal. Setting `EFFECTCRAFT_SPLICE_REPLAY`, `EFFECTCRAFT_PERIOD_REPLAY` or
`EFFECTCRAFT_TESSERA` restores the explicitly selected replay policy. AV1 requires
8-bit even-sized output with no hold encoder and matching sequence headers.

The proof covers a hidden solid used directly as an alpha matte. Every sample in
the group must match the source group in layer activity and position, including
the hidden matte. For moving visible solids the renderer also compares adaptive
sample counts and every shutter placement. Blurred hidden providers, expressions,
adjustments and nested mattes remain ineligible for this proof. The packet
planner still checks the rate mode and closed samples. An earlier disk hit
takes precedence. The receipt counts packets muxed from this movie separately from
frames loaded from disk. Warm and cold wall time remain unmeasured.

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
