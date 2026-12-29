# Hardware video export

Native CLI renders can select [trusted providers](tessera/hardware.md) in preference
order with `--video-helper API=ABSOLUTE_PATH`. Embedders can opt into
`installed_video_helper` with the running executable’s absolute directory.
It looks in the adjacent `helpers` folder or the bundle’s `Contents/Helpers`
on macOS. Discovery launches nothing. Projects cannot select programs.
Native sessions automatically consider calibrated bundled providers for
eligible H.264 and HEVC movies. The standalone file exporter and browser
path stay on software.

## Choosing a video encoder for a CLI render

The encoder and compositor are independent. For example,
`render --demo --out movie.mp4 --gpu --video-encoder software` keeps GPU
rendering available while selecting the built-in video encoder.

- `--video-encoder auto` keeps the session default, including the installed
  calibration and live probe checks. In the absence of a matching bundled
  provider the built-in encoder remains available.
- `--video-encoder software` bypasses video helpers. Both software and auto
  also work with `render --queue`.
- `--video-encoder hardware --video-helper vt-probe=/absolute/path/to/helper`
  requires an encoder-reported hardware session for one H.264 or HEVC
  bitrate render. Each helper must use a named live probe. The host tries
  candidates in order. A bridge that only confirms the API cannot satisfy
  this choice. If no session qualifies or the first submission fails, the
  render fails and leaves the previous movie in place. A saved HEVC quality
  setting still applies. Use `--bitrate` to request bitrate control explicitly.

The choice applies to this invocation. Deadline proxy renders use their own
exporter and reject the selector. Omitting the selector preserves existing
helper commands, including external software encoders and raw VT trials.
With a named probe, `--require-hardware` alone requires the API and disables
software fallback. Combining it with forced Hardware retains the stricter
session requirement. Neither option certifies quality parity.

## Reading an encoder decision

With `--json`, compare `requestedVideoEncoder` with each rendered item's
`timing.movie.choice` and `timing.encoder`. The latter includes provider
details or the reason for a refusal. `requireHardwareSession` records forced
Hardware and `requireHardwareApi` records the separate API flag.

Set `EFFECTCRAFT_ENCODER_TRACE=1` to include `timing.movie.encoder_attempt`
on successful movies that went through external encoder admission. It is
absent by default and when no external open was attempted, including a
complete cache hit before Auto selection. This switch changes no routing.

- `evidence` distinguishes `Declined`, `External`, `HardwareApiOnly` and
  `HardwareSessionReported`. It describes the first open. The final choice
  still reports a later retry or cache hit.
- `open_seconds` includes request validation, resource admission, helper
  startup and all candidates tried. A refusal can precede helper launch.
- `discarded_seconds` appears only for a software retry after a confirmed
  pre-dispatch refusal. It includes the open, speculative work and teardown.
  Both durations fall within `timing.wall_seconds`. Never add them together.
  A terminal failure returns an error without a successful movie receipt.

## What reaches an encoder

The [video protocol](video-helper-protocol.md) separates a capability advertisement
from a successful session. The host negotiates H.264 High, HEVC Main or Main10
for compatible MP4 jobs. Each provider must accept the actual input depth,
colour, geometry and rate request. A provider name or a successful probe alone
does not establish support. See the [quality and readback policy](tessera/arena-5.md)
for VideoToolbox. Quality equivalence and throughput remain unmeasured on this merge.

Provider startup can advance to the next trusted command or disclose software
fallback with the original settings. After submission, an error stops the movie.
The host accounts for packet delay, validates timestamps and parameter sets,
drains the session and stages the output before publication. Packet inspection
cannot prove reconstruction or perceptual fidelity. The 256 MiB exchange limit
excludes child and driver allocations.

## Repeated software fallback

Native helpers allow software history by default. Set `EFFECTCRAFT_FALLBACK_HISTORY=0`
before creating the exporter to disable it. An explicit value other than `1` disables it.
This does not create a disk cache.
An explicit provider still negotiates the requested session on every job.
Automatic selection first looks for a complete built-in H.264 or bitrate HEVC
movie when the strict store already has encoded entries. It opens the software
configuration to match the sample entry and timing, then retains the validated
packets or disk cursor through muxing. A hit reports cached video, skips the
hardware probe and rebuilds audio. A miss releases the candidate and its
worker reservations before ordinary provider selection. A cache containing
unrelated entries can therefore add setup and frame-key work on a miss.

Only a refusal before rendering can enable software capture or partial group
reuse with a configured provider. A provider that opens
successfully cannot read or populate it, even if the first frame fails locally before
dispatch. Cancellation and uncertain writes never trigger cache replay.

Reuse across exports requires strict file exports with a configured disk cache. Even groups, staged
timelines, deferred readbacks and per-frame logs stay out. H.264 and bitrate-controlled
HEVC or AV1 require a complete matching built-in video history. A miss encodes that
whole video with the selected encoder.

On Unix the file exporter allows larger, complete H.264 and bitrate-controlled
HEVC or AV1 MP4 histories by default for strict jobs with a disk cache.
Direct software exports and permitted helper refusals share these histories.
Set `EFFECTCRAFT_CONTINUOUS_SPILL=0` to keep only buffered histories or
`EFFECTCRAFT_CONTINUOUS_SPILL=1` to request streaming on other native
platforms. Automatic selection can replay a complete stored movie before
opening a provider. An explicit helper must decline at open and allow
fallback history. A successful helper continues to supply every packet.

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
