# SVT shared input experiment

> Historical first pass. See [the live SDK follow-up](astra50-svt-helper2.md)
> for the required probe key packet, second initialization, slot ownership
> proof and stricter interpolation and overlap checks.

## Before code

Base b3ea0f47c. The installed SVT CLI already runs a P10 trial, checks
IVF and goes through the host's MP4 sample checks. Arena 6 recycles two
buffers inside Rust. Neither gets pictures across processes in shared
memory. Retain both routes. The integration branch also has a separate
AV1 peak-rate match fix at 098462fc1. Do not duplicate it here.

**Hypothesis.** A pinned Linux sidecar reading tight I420 from a bounded
shared-memory ring can save the owned-frame clone and raw stdin traffic.
SVT P4, P6, P8 and P10 may trade rate for throughput differently on long
encoder-bound AV1 movies. A cheap render and many idle cores are the best
case for a large gain. For 10×, even a free encoder loses if the exposed
non-encoder work takes over 10% of today's cold export. Test that first
with the same render, transport, audio and publication costs.

**Try to disprove it.** Withhold packets beyond ring depth. Consume slots
independently, wrap several times, then replay an old release. Check for
corrupt input, deadlock, unbounded output and stale acknowledgements.
Reject on early exit, partial output, reordered timestamps, missing EOS,
wrong colour, depth, configuration or key distance, or prior-file damage.
A 4K IPC tax above 10% compared with the same encoder on the same planes
is a reason to keep this in the lab.

**Ship gate per build and preset.** Measure whole-export wall including
trial through durable publish against the current native encoder. Require
at least 1.5× geometric mean across the corpus, no scene below 0.9×,
BD-rate at most +2% overall and +5% worst scene for each of Y, U and V.
Require at least four overlapping rate points, independent decode, seek,
metadata, audio and fault evidence. A missing class, fallback presented
as a speedup or unmeasured recipe cannot pass. No automatic promotion.

Exercise demo, title, cards and motion, long motion, decoded footage,
heavy effects and 4K including short movies. Look for spawn costs on
short titles, render contention on heavy scenes, and bandwidth or memory
losses on UHD. Alpha, 10-bit and odd geometry are refusal controls. They
must retain their semantics on the ordinary route and never enter the
speed average. No measurements or local builds in this lane.

## Source handoff

Linux only. Explicit experiment, disabled by default. No local builds,
checks, CI or measurements. No change to the installed `svt-av1` CLI
recipe, codec defaults, workflows or release packages. The native app
stays safe Rust. The separately built C sidecar is an exception to the
Rust preference to use the operator's versioned SDK directly outside
the host. No encoder source, library, binary or new Cargo package is
vendored. SDK, linked build, licence and distribution approval remain
with the operator.

The sidecar targets the public [4.0.0 encoder API](https://gitlab.com/AOMediaCodec/SVT-AV1/-/raw/v4.0.0/Source/API/EbSvtAv1Enc.h)
and [picture types](https://gitlab.com/AOMediaCodec/SVT-AV1/-/raw/v4.0.0/Source/API/EbSvtAv1.h).
An example operator build with a matching static SDK, untried here, is

```sh
cc -O2 -std=c11 -pthread -I"$SDK/include/svt-av1" helpers/svt/effectcraft-svt.c \
  "$SDK/lib/libSvtAv1Enc.a" -lm -o effectcraft-svt
```

Use an immutable trusted installation. Prefer static SVT linkage so the
required executable SHA-256 also identifies the codec. A dynamic library
can change under the same program pin. The helper checks the runtime
version, which cannot distinguish two builds of the same release.
The child gets an empty environment and no project or destination path.
The host opens and hashes the selected ELF, then launches its descriptor.

For a bitrate AV1 MP4 render, append one explicit selection such as
`--video-helper svt-shm-p8@sha256:HEX=/opt/enc/effectcraft-svt`.
Replace HEX with the full program digest. Treat every rung as experimental.

| API | Requested preset | Regime to challenge | Measured |
| --- | --- | --- | --- |
| svt-shm-p4 | 4 | Quality on texture and footage | No |
| svt-shm-p6 | 6 | Mixed motion and graphics | No |
| svt-shm-p8 | 8 | Encoder-bound cold export | No |
| svt-shm-p10 | 10 | Draft and IPC ceiling | No |

Only progressive, limited Rec.709 opaque 8-bit I420 at an explicit target
bitrate qualifies. Reuse the installed provider's input bounds. The
request uses low-delay closed groups and disables temporal filtering and
overlays. Parallelism level 2 is requested at width ≥1920 with ≥8
available logical processors, level 1 otherwise. These are tentative
levels, not CPU quotas. No CRF translation, automatic ladder selection,
independent GOP restarts or packet reuse. A failed open can decline.
Failure after input aborts the staged export.

### Protocol and risks

* Two anonymous file slots under Linux `/dev/shm` occupy 24,883,200 bytes
  at 3840×2160. Require a tmpfs mount and accessible `/proc/self/fd`.
  The host writes tight planes directly with positioned writes. The child
  maps a read-only descriptor on fd 0. A shared-memory write and codec
  import still cost bandwidth. Include tmpfs pages, codec buffers, sockets
  and the whole process tree in the memory measurement.
* A duplex Unix socket on fd 1 uses little-endian u32 words. Open sends
  `SVT1`, preset, width, height, rate numerator and denominator, frame
  count, kbps, key interval and parallelism level. Accept echoes those
  words after initialization followed by length and sequence header
  (≤4096 bytes). This replaces the CLI trial and its second startup.
  Export validates av1C before input and checks in-band headers and
  sample order. Successful initialization does not prove effective
  settings or future key spacing. Verify them separately.
* Submit sends ordinal i after writing slot i modulo 2. Replies are
  `0 i` after input import, `1 i length payload` for one displayed
  temporal unit up to 16 MiB, and `2 count` after EOS and deinitialization.
  Require ordered releases and output, exact count, EOF and success.
  A reader thread can block in the low-delay receive call independently
  of submission. The host pulls replies when it needs credit or drains.
  Eight outstanding pictures bound encoder delay. Uncollected packets
  have a separate eight-packet cap. Each reply has a 30-second deadline.
  The host kills and reaps a failed child. File operations, hashing and
  OS teardown remain cooperative.
* **Unproven ownership assumption.** The sidecar releases the source
  after a successful send_picture. Before promotion, alternate high
  contrast Y/U/V sentinels and immediately overwrite released slots.
  Compare independent reconstructions against a no-reuse control with
  identical input and codec settings. Reject a build that retains
  pointers, cannot emit a usable header before input, clamps presets,
  exceeds the delay budget or misses a requested key. Kill the child
  during open, packet writes and drain. Inject tmpfs exhaustion,
  cancellation and destination write failure. Check previous-file
  preservation and absence of surviving children.

### Isolated VQ and contention experiment

For the pinned 4.0.0 operator build, compile **both** lab peers with
`-DSVT_TEST_VQ`, retaining `-DSVT_TEST_KEEP_SLOTS` on the second.
Run `python3 -B helpers/svt/check_wire.py ROTATING RETAINED --vq`.
SVQ1 limits this experiment to P8 and P10, level 1, requesting tune 0
and variance boost. The lab peer restricts its inherited affinity to at
most two logical CPUs, leaving at least one outside that mask. This
limits CPU placement, not thread count. Check worker affinities, actual
variance boost, renderer contention and SDK receipts independently.
Record a hold on any override, including forced PSNR in low delay.
A clean parse cannot prove effective variance boost. The ordinary host
uses SVT1 and declines these lab binaries. No default changes.

### Evaluating evidence

The offline host example `svt_gate` reads one JSON object on stdin.
Exit 0 qualifies that evidence only, 1 misses the numerical budget,
2 holds missing, unsuitable or failed evidence. This is a release
decision aid. It never enables a runtime backend. The evaluator trusts
the measurement producer's attestations and digests. It cannot perform
an independent decode or authenticate the report. Retain raw evidence.

| JSON field | Required content |
| --- | --- |
| preset | One of 4, 6, 8, 10 |
| helper, app, evidence | SHA-256 hex strings identifying the static helper, same-head app and raw evidence archive |
| proof | Object with decode, seek, metadata, audio, faults, effective_settings, slot_reuse and paired_cold all true |
| controls | alpha, deep (10-bit), odd each declared declined or verified-fallback |
| scenes | The twelve objects below, one per distinct source |

Use demo (300 frames), title (180), cards (90), moving, grid and
footage (60 each), fractal, three, mattes, mblur, moving4k and cards4k
(30 each). The last two use 3840×2160, others 1920×1080. Preserve the
fractional demo grid and footage audio. Use equal-duration sweeps from
the same raw source planes on one host. Also stress long motion and
short tails outside the fixed census.

Each scene has integer width, height, frames, the source plane digest
`source`, and arrays `native` and `svt` ordered by target kbps. For
every scene supply `native_render_ns` and `svt_render_ns`, five paired
measurements of renderer work during the same cold runs with the patched
native encoder and SVT respectively. Exclude encoder waits. Hold the
scene if SVT slows the median renderer time by more than 5%. For
each 4K scene include `helper_encode_ns` and `direct_encode_ns`, five
positive integer times each at the same settings and input, to isolate
IPC. Require helper median ≤1.10× direct median. Each rate point has

* `backend` equal to `native` or the exact selected API with
  `@sha256:HEX`, matching the observed backend and pin on every run.
* `source` matching the scene, `verified` true only after independent
  checks of each trial, positive integer `kbps` and `video_bytes`
  (actual video sample payload), and `wall_ns` with five positive
  integer cold whole-export times from counterbalanced pairs.
* `y`, `u`, `v` as finite PSNR in dB calculated after pooling per-plane
  squared errors over the full independent decode. Hold lossless or
  flat curves for separate assessment.

Require ≥4 common target rates with strictly increasing actual size
and quality. Integrate piecewise linear log bytes and log median wall
time over each plane's shared PSNR interval, covering at least half
the larger span. No extrapolation. Report per-scene speed using the
least favourable plane, BD-rate per plane, geometric means of ratios
and worst values. Missing evidence cannot pass. The source tests include
synthetic boundary cases only. No measured receipts exist here.

**Verdict.** Hold all four rungs. No speed, memory, quality or universal
cold-export claim. The most promising additional saving for short jobs
is avoiding a second initialization and up to ten trial pictures.
