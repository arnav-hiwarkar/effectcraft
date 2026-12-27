# Pinned FFmpeg software export on Linux

The opt-in routes use the same Export API as [installed software encoders](opus-software.md).
Choose a bitrate and either libaom AV1 realtime 8 or low-delay x265 HEVC. No executable, library or licence
is supplied by EffectCraft. No project, script in the project or media file picks
the command. The operator supplies a trusted native binary and its expected SHA-256.

## Getting and selecting the helper

Obtain an approved Linux build from a reviewed supplier or build from a
[verified FFmpeg release](https://ffmpeg.org/download.html). Record provenance,
build options, library versions and digests with the experiment. Verify the digest
against a trusted manifest before installation. Use a read-only installation with
trusted loader and library paths. The executable hash does not pin shared libraries.
Never substitute a binary on the strength of its filename.

1. For the pipe route obtain a build with rawvideo and pipe. AV1 needs IVF,
   libaom-av1 and its aom-params option. HEVC needs the HEVC elementary
   muxer, libx265 at the selected depth and its x265-params option. Inspect the exact binary with
   `-version`, `-buildconf` and `-h encoder=libaom-av1`.
2. For shared memory, the separately built peer needs a matching approved
   libavcodec with libaom enabled and libavutil. An example external build is
   shown below. It is outside the application build and needs its own review.
3. Install the selected executable at an absolute path with the indicated basename,
   or under `helpers/` beside the resolved CLI executable. No automatic download,
   directory enumeration, PATH lookup or current-directory fallback occurs.
   Replace HEX with the corresponding 64 hex digits. Choose the route explicitly
   when submitting a bitrate job.

```sh
cc -std=c11 -O2 -Wall -Wextra -o effectcraft-ffmpeg helpers/ffmpeg/effectcraft-ffmpeg.c \
  $(pkg-config --cflags --libs libavcodec libavutil)
```

```text
--video-helper ffmpeg-aom-rt8@sha256:HEX=/opt/effectcraft/helpers/ffmpeg
--video-helper ffmpeg-x265@sha256:HEX=/opt/effectcraft/helpers/ffmpeg
--video-helper ffmpeg-x265-10@sha256:HEX=installed
--video-helper ffmpeg-shm-rt8@sha256:HEX=/opt/effectcraft/helpers/effectcraft-ffmpeg
--video-helper ffmpeg-shm-rt8@sha256:HEX=installed
```

The host verifies a regular executable ELF without set-id or group/world write,
checks file identity around hashing, and launches the open descriptor with an
empty environment (the pipe sets LC_ALL=C). Use distinct pins. The normal CLI
does not speak the shared protocol. Installation is opt-in even when the files exist.

## Static FAV1 delivery

Linux opt-in `ffmpeg-shm-rt8-hold@sha256:HEX=installed` uses the pinned
FAV1 sidecar. Require one proven static picture and two or more complete
groups at the requested key interval, at most 600 frames. A failed
proof or open permits Craft fallback before dispatch. After the first
command byte, errors abort staged output. The two ring slots must be
identical. Every later picture needs exact equality or the matching
retained generation. Require a clean drain, one initial key, continuous
timestamps and payload within the requested budget before replay.

For 600 pictures at interval 60, the model predicts 60 live commands
and nine replayed groups. The child exits after the seed. Rendering,
comparison, mux and audio costs remain. Rate history resets may change
quality. Unmeasured against 0.27.1. No default selection.

## Contract and refusal

Accept opaque progressive, limited-range BT.709 4:2:0, even dimensions
from 64×64 through 4096×2160, 1–120 fps, and 50–100000 decimal kbps. The request
must fit the existing software frame, denominator and key interval limits. The
host submits one displayed picture per tick and owns audio, timestamps, mux,
output staging and publication. The helper gets no project or destination path.
Rate, tile count, speed and threading are requests. A successful trial cannot
prove effective controls or a quality win.

* **HEVC pipe** uses tight NV12 for `ffmpeg-x265` or high-aligned little-endian
  P010 for `ffmpeg-x265-10`. The selection must match the movie depth. Both
  accept planar fallback input at that depth and interleave UV in the writer
  slot. The fixed raw frame size gives the record boundary. There is no
  private length prefix on stock FFmpeg stdin. The host requests ultrafast,
  zero latency, one frame worker, closed GOPs, no B frames, AUDs and repeated
  VPS/SPS/PPS. Annex B picture boundaries use the next AUD or clean EOF.
  The host checks the trial configuration, strips delimiters and parameter
  sets for MP4, compares later sets and assigns timestamps by ordinal.
  Each packet remains provisional through child exit and export validation.
  Settings are requests. This experiment carries no quality qualification.
* **AV1 pipe** uses [rawvideo](https://ffmpeg.org/ffmpeg-formats.html#rawvideo)
  with explicit size, format and frame rate, passthrough timing, zero lag,
  bounded input analysis, one second of requested rate buffer and
  [libaom options](https://ffmpeg.org/ffmpeg-codecs.html#libaom_002dav1)
  for colour. AV1 takes 8-bit I420 only. A short disposable trial checks key spacing and configuration.
  The live process receives tight Y, U, V through stdin. Separate pipe workers
  bound outstanding pictures to 32, close stdin at the declared count and drain
  stdout. Use `-xerror` to fail on a partial raw picture. A whole missing
  picture can still produce a successful exit and a short stream.
  Require AV01 IVF v0, matching grid, sequential timestamps, one
  displayed picture per packet, stable sequence, exact count, EOF and clean exit.
* **Shared** uses FAV1 below. The host keeps the existing two-slot AV1 ring
  and packet validator. The child imports changed spans into two aligned,
  writable frame allocations. The codec may retain references, in which case
  making a frame writable can copy the previous contents. This is a transport
  optimization. Each ordinal still gets a new encode and rate-control decision.

Both pipe recipes declare the raw input matrix, transfer, primaries and range
as well as the output tags. Output tags alone can cause an implicit colour
conversion before encoding. This changes bytes relative to older AV1 runs.
Use fresh reference sweeps.

A missing or mismatched executable, failed trial, incompatible configuration
or failed shared handshake declines before picture one. Follow the ordered
adapter chain, then the built-in Craft encoder when allowed. An invalid operator
specification fails parsing. Cancellation stops the job. If a first FAV1 or SVT1 slot
upload fails or the peer disconnects before accepting any command byte, the
host can discard the failed session and retry with the built-in encoder.
An AV1 or HEVC pipe failure before queueing its first picture also permits
a fresh encoder. The producer receives its first slot only after the
worker has verified the executable, spawned the child and set up both
pipes. A queue acceptance closes fallback even if the child exits before
reading that picture. A partial shared command also closes fallback.
After dispatch, failure aborts staged output. This port has no
independent segment checkpoint from which to restart safely.
Never splice another encoder into the stream. Inspect the actual encoder
receipt, including prior declines, before counting a run. Use an explicit
pipe recipe after the shared recipe only if both installations are approved.

A clean pipe exit must also reconcile expected and written plane bytes,
picture and packet counts, first output credit, peak in-flight count and
any reusable slot counts. The transport receipt reports elementary
payload bytes before conversion to MP4 samples. Unavailable effective
settings stay explicitly unknown. These counts do not prove quality.

## Independent helper joins

**Unmeasured.** The Linux `helper_link` driver takes a complete raw
shot at each editorial boundary. For a separate check of software
parameter stability and FFmpeg decoding, supply trusted absolute paths
and an independently approved helper digest to the Python 3.11+ oracle.

```sh
python3 -B helpers/ffmpeg/check_joins.py --driver /opt/bin/helper_link \
  --recipe ffmpeg-x265 --helper /opt/bin/ffmpeg --helper-sha256 "$PIN" \
  --ffmpeg /usr/bin/ffmpeg --ffprobe /usr/bin/ffprobe
```

Repeat per installation and recipe. The program generates 20 distinct
shots, a single chroma-byte change and a shorter edit at 30000/1001 fps.
It compares the independent MP4 configuration hashes and links 51 shots
in one invocation. Require the expected reuse count, exact sample timing
and sync flags, limited BT.709 metadata, unchanged compressed packets
and decoded frames. At each of 50 joins it seeks inside the first sync
picture with preroll retained and compares the entire shot again.
Any difference holds that path for investigation, including differences
from nondeterministic encoders. Preserve the JSON report with its pins.

This synthetic video-only screen covers one decoder installation and
one small raster. Other players, full-resolution content, audio sync,
quality, bitrate cost and whole-export speed need independent evidence.

## FAV1 wire

All integers are little-endian u32. Child fd 0 is a read-only mapping source
for a private file in /dev/shm, exactly two tight I420 pictures. Child fd 1
is a duplex Unix socket. No raw addresses, file names or arbitrary arguments
cross it. This dialect differs from SVT1, which keeps four-byte input commands.

1. Host sends 40 bytes containing ASCII FAV1, speed 8, width, height, frame
   rate numerator and denominator, count, kbps, maximum key interval and
   requested thread count (1–16). The child validates shape and mapping size.
2. Encode and drain a disposable neutral key picture with identical controls.
   Open the live session and allocate both frames. Echo the exact 40 bytes and
   a length-prefixed probe packet (1–65536 bytes). The host validates the key
   and sequence against the request before submitting any project picture.
3. Each command is an ordinal followed by three (offset, length) pairs relative
   to Y, U and V respectively. Ordinal i uses slot i modulo two. The first two
   require full planes. Later spans replace bytes relative to i−2 in that slot.
   A zero length keeps a plane. The host requires a released generation and
   an immutable identity or exact comparison for a repeat or patch. Otherwise
   send full planes. The peer splits spans at row boundaries for padded frames.
4. Child sends (0, i) after importing all changes, then (1, i), packet length
   and at most 16 MiB of compressed data. The host tracks slot releases
   separately from packet credit with at most eight outstanding pictures.
   The peer requires synchronous one-packet output with PTS and DTS equal
   to i. Delay, reorder, extra output or missing packets fail this dialect.
5. At count, [drain libavcodec](https://ffmpeg.org/doxygen/trunk/group__lavc__encdec.html)
   with a null frame. Require EOF without extra packets, then (2, count),
   socket EOF and successful process exit. A malformed reply, stale generation,
   stall or failed write invalidates the session. Short writes resume at
   the unsent suffix. Poll timeouts and interruptions check cancellation and
   the original message deadline before retrying. The host kills and reaps
   the child on abandoned work.

## Helper deployment and input ownership

For a reproducible deployment, record the absolute executable path and
`@sha256:HEX` pin for each recipe alongside its build and licence inventory.
On Linux, any pinned software recipe below also accepts `installed` to resolve
the protocol's fixed executable under the CLI's `helpers` directory.
For example, `--video-helper svt-av1@sha256:HEX=installed` selects
`helpers/SvtAv1EncApp`. Changing the recipe to `svt-shm-p8` requires the
separate peer and its own pin. A missing or mismatched binary cannot switch
to a PATH lookup. Absolute paths keep their existing behaviour.

Verification checks cancellation between 64 KiB reads. Shared helper discovery
also checks the trial deadline directly. Dropping a timed-out pipe trial signals
the verifier before joining its worker. These checks cannot interrupt a blocked
filesystem operation. Use a local, immutable installation.

| Selected recipe | Executable | Host handoff |
| --- | --- | --- |
| `svt-av1`, `svt-av1-scene`, grain variants and `svt-av1-offline` | SvtAv1EncApp | I420 pipe. Scene grain reads the first real luma plane before live startup. |
| `aom-av1`, `aom-av1-good6`, `kvazaar`, `kvazaar-wpp` | aomenc or kvazaar | I420 pipe |
| `ffmpeg-aom-rt8` | ffmpeg | I420 pipe |
| `ffmpeg-x265`, `ffmpeg-x265-10` | ffmpeg | NV12 or P010 pipe |
| `svt-shm-p8`, `svt-shm-p8-hold` | effectcraft-svt | SVT1 slots |
| `ffmpeg-shm-rt8`, `ffmpeg-shm-rt8-hold` | effectcraft-ffmpeg | FAV1 slots with their own ownership rules |

On successful pipe drain, `borrowed I420` counts immutable pictures received
by the writer adapter. Eligible inputs have even dimensions and tight 8-bit
planes with exact allocation capacities. A writer credit holds the original
owner in place of a staging buffer. Other pictures use the existing copy path.
Each loan avoids staging 3,110,400 bytes at 1920×1080 or 12,441,600 bytes at
3840×2160. The full picture still crosses stdin. Compare this count with
pipe pictures and input bytes before attributing any timing change to lending.
Keep shared-memory SVT1 and FAV1 measurements separate.

## Licence and delivery review

This matrix records review boundaries. Separate processes alone do not grant
redistribution or patent rights. Obtain a decision for the exact build and
distribution territories before shipping. Keep unreviewed builds operator-only.

| Component | Review boundary |
| --- | --- |
| [FFmpeg](https://ffmpeg.org/legal.html) | Default LGPL 2.1 or later. Optional GPL components change the FFmpeg build's terms. Inspect version flags, linked libraries, source offer, notices and relinking obligations for the peer. Exclude nonfree configurations from redistribution. |
| [x264 and x265](https://ffmpeg.org/general.html) | Standard GPL integrations require GPL-enabled FFmpeg. Review any separately obtained terms and AVC or HEVC patent rights independently. Only the explicit HEVC pipe recipes select x265. |
| [SVT-AV1](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/master/LICENSE.md) | BSD 3-Clause Clear. Review the separate patent terms and transitive notices. Existing SVT1 recipes use their own binary. |
| [libaom](https://aomedia.googlesource.com/aom/+/refs/heads/main/LICENSE) | Preserve notices and check the [patent grant](https://aomedia.googlesource.com/aom/+/refs/heads/main/PATENTS) and third-party components of the pinned revision. Both new recipes require this encoder. |
| [Kvazaar](https://github.com/ultravideo/kvazaar) | BSD 3-Clause implementation. Review HEVC patent coverage separately. Existing direct recipes remain independent. |

## Falsification and shipping

Hypothesis: inexpensive libaom can dominate the comparison on dense AV1 jobs.
FAV1 can also avoid nearly all host writes and peer imports after the first
two pictures of an alternating hold. Kill the latter hypothesis if slot reuse
does not reduce measured whole-export time against the pipe at matched quality.
A 10× whole-export result from encoding alone requires other serial work below
10% of baseline time. Reduced transport bytes cannot establish that.

Run the transport oracle with trusted absolute tool paths and Python 3.11+.
It requires a complete packet before closing stdin with at most 32 raw frames
at 120 fps. Default probing can otherwise stall at the input credit limit even
when a short trial succeeds. It also forces short pipe writes, delays the first
read, drains in seven-byte chunks and checks incomplete input and output.
For the 30000/1001 fps clips, ffprobe must report one tick per decoded
picture from PTS zero on a 1001/30000 time base. The negative controls
alter the clock, shift the origin or duplicate a timestamp while preserving
the compressed pictures. Decode uses passthrough timing. FAV1 wraps
ordinals in a synthetic IVF grid here, so check the exported container
separately before scoring.
The pictures use a fractional grid, alternating poses, cross-row edits,
chroma changes and exact repeats. The optional peer check splits commands
and reads replies in fragments, then compares full and sparse uploads by
hashing the entire independent dav1d reconstruction.
It exercises the binaries directly, outside the Rust host.

```sh
python3 helpers/ffmpeg/check_transport.py /usr/bin/ffmpeg /usr/bin/ffprobe \
  --sidecar /opt/effectcraft/helpers/effectcraft-ffmpeg
```

Check the HEVC port directly with the following command.

```sh
python3 helpers/ffmpeg/check_hevc.py /usr/bin/ffmpeg /usr/bin/ffprobe
```

The checker compares packed and planar samples, including the two low
10-bit code bits. It checks closed key boundaries, colour, declared rate,
picture count, format and equal decoded frames. Elementary HEVC has no
container PTS. Verify the final movie independently. Compare the 8-bit
recipe against `craft-hevc` and keep Main10 out of the 8-bit quality gate.

Run the [paired promotion and perceptual gates](software-bd.md) independently
for each AV1 recipe against craft-av1. Require the selected receipt and independent
decode, exact timing, sync, key seeks, range, colour, dimensions, metadata and
clean cancellation. Include demo, title, cards, moving, footage, heavy, cards4k,
moving4k, footage4k and short plus alpha, 10-bit and odd refusal controls.
Add repeated and sparse overlays to the transport comparison. Record cold
whole-export time including the trial, peak process-tree memory, payload and
published bytes, chroma, temporal dips and worst frames. Hold on missing proof,
unsupported input admitted, any fallback counted as success, or a local fitted
regression. The existing numerical promotion threshold is 3× geometric mean
speed per plane with no losing scene. A 10× claim needs its own measured regime.

### Local transfer cost

Run `python3 -B helpers/ffmpeg/pipe_cost.py` on Linux to compare a pipe
with two shared slots written by pwrite. Each reader checksums every byte
and acknowledges every picture. The sender checks the checksum against
three alternating generations to catch premature slot reuse. One untimed
picture precedes eight timed pictures, with five alternating-order pairs.
JSON lines include every sample and the median wall and combined CPU
milliseconds per frame. Both processes and the round trip count.
Setup, conversion, rendering, encoding, pipelining and muxing are excluded.
The formats describe payload size only. Scheduling can dominate the wall
measurement. Retain the simpler pipe unless a paired cold export shows at
least 5% whole-job savings and passes the movie and quality checks above.

### Raw encoder comparison

Run one recipe per source, with two distinct trusted builds of the
`encbench CODEC SOURCE WIDTH HEIGHT FPS FRAMES OUTPUT kKBPS` driver
and a trusted FFmpeg installation. Each driver must print its codec,
target, geometry, bit depth and frame count in its normal receipt.
Use the same compiler, flags, threads and host for stock and patched
Craft. Keep the build manifests and library versions with the results.
The recorded file hashes identify tools, they cannot establish build
provenance. No driver is built or installed by this experiment.

```sh
python3 -B helpers/ffmpeg/encoder_oracle.py --recipe library-svt8 --regime moving \
  --ffmpeg /usr/bin/ffmpeg --ffprobe /usr/bin/ffprobe \
  --stock /opt/stock/encbench --patched /opt/patched/encbench \
  --source /data/moving.yuv --width 1920 --height 1080 --fps 30 --frames 60 \
  --rates 1000 1500 2200 3300 5000 7500 11000 16500 > moving.json
svt_gate --encoder < moving.json
```

The host example reuses the whole-export gate's linear and cubic
integrators. The input is an exact-length limited BT.709 I420 file
without a header. A private copy feeds every process. The reported
wall time includes process startup, file reads, encoding, mux and
close. It excludes preparation, measurement and rendering. Five cold
processes per point run in rotating order. Require identical movie
hashes across repetitions. The first copy supplies packet bytes, key
and presentation checks and pooled PSNR for each decoded plane.
Missing tags hold the result even when raw sample ratios are available.

Library controls are `x264`, `library-x265`, `library-svt8`, `library-svt10`,
`library-svt12`, `libaom` (good),
`libvpx` (VP9), `rav1e`, `kvazaar` (FFmpeg libkvazaar) and diagnostic
`openh264`. Random-access SVT VQ is distinct from low-delay shared
memory. For one candidate-only trial per rate use `--smoke` without
the Craft binaries. Smoke rows and all library controls are diagnostic
only. Historical svt8/10/12 rows describe random-access VQ and x265
rows describe ultrafast with default prediction. Historical libaom
rows used good 6 with default lag. All used FFmpeg bitrate targets.
Older pipe reports lacking policy and cut receipts require a fresh run.

Require four or more samples from each ladder inside every shared
quality interval, covering at least half the larger span. The weaker
mean speed and larger mean BD loss across both fits must meet 1.5×
and ≤2% against patched Craft on **every** plane. Kvazaar needs 2×
and ≤5%. Report stock separately. A review result still needs whole
exports, perceptual quality, seek and visual controls. No hidden
retry, automatic fallback or backend selection occurs here.

### Independent helper shots for the linker

**Unmeasured, Linux, opt-in.** The host's `hardware::HelperLinker` takes
one independently rendered editorial shot per call. A linker instance
owns a specific operator-approved executable pin, provider, worker
budget, rate policy, colour, size, depth, clock and keyframe limit. Keep its
runtime libraries immutable and drop the instance when any installation
or policy changes. Nothing is shared across instances, on disk, with
ordinary continuous rate histories or with the quality-mode cache.

Pass the exact number of pictures and their tight bytes to `link`. Use
`ShotInput::I420` for `aom-av1-good6`, `svt-av1`, `kvazaar` and
`ffmpeg-aom-rt8`, `Nv12` for `ffmpeg-x265`, or high-aligned little-endian
`P010Le` for `ffmpeg-x265-10`. Input must be opaque, progressive,
limited BT.709. The cache compares SHA-256 of every input byte and the
picture count within that instance. A ripple changes placement without
changing the bytes of a later shot. Ordinary calls pay for obtaining
and hashing those bytes. Callers already retaining an immutable shot
can call `prepare` once, then `link_prepared` at each new placement.
The typed borrow binds the digest to the actual input for its lifetime.
Changing the bytes requires a fresh preparation. A different pin,
provider, geometry, clock, rate, key limit or worker budget is refused.

A prepared hit skips a full picture scan. On misses the scoped writer
borrows the original planes directly. For a 1920×1080 NV12 picture this
removes 3,110,400 bytes of application staging copies by construction.
Pipe writes and any rendering still apply. Wall time is unmeasured.

A miss starts a fresh pipe and rate controller. The helper sees no
destination or project. All MP4 samples remain private until complete
drain and clean exit. Require one initial shown AV1 key or HEVC IDR,
no other key, consecutive local times and exact sample count. Check
slice or OBU structure, HEVC picture order and exact configuration bytes
against the first accepted shot. The application owns muxing. Add the
shot start in output clock units only at placement. Rebuild audio once
on the continuous timeline. A rejected shot supplies no partial packets.
The caller can retry from that boundary only with a compatible sample
description. Otherwise abandon the private movie and rebuild with Craft.
Stop cancels the operation. The example aborts on failure.

The in-memory cache uses least-recently-used eviction, at most 1024
shots and an explicit capacity budget for packet vectors and payloads.
A miss may need another budget's worth of temporary packets plus codec
working memory, configuration and input storage. The `helper_link`
host example caps retained packets at 128 MiB and each raw shot at
512 MiB. Its new video-only MP4 is staged beside the requested path.

```sh
helper_link "ffmpeg-x265@sha256:$PIN" /opt/ffmpeg master.nv12 result.mp4 1280 720 30000 1001 82 5000 48 19,60
```

The final argument contains interior output picture indices snapped
by the caller as in [Export](../../crates/export/src/cuts.rs), or
`-` for one shot. No fixed grid is synthesized. Test an exact A/B/A
input, then change just the last chroma byte of the second A. Check
`reused`, independent decodes and seeks, PTS, duration and colour.
Any stale hit or changed reconstruction against independent encodes
kills reuse. Cache speed, decoder interoperability and rate-control
effects remain unmeasured.

### Offline quality shots

For the pinned SVT random-access path use a quality token in the rate
position. The ordinary bitrate recipes still require decimal kbps.

```sh
helper_link "svt-av1-offline@sha256:$PIN" /opt/SvtAv1EncApp master.i420 result.mp4 1280 720 30000 1001 120 q70 60 39,79
```

Each shot must fit one closed group, last at least a second and have
at least 33 pictures. Group shorter shots at editorial boundaries before
submission. The driver never changes the cuts. Every miss runs an
independent pinned quality session. Validate the complete group with
fresh reference slots before admission, including the first key, exact
sample clock, hidden references and matching sequence. No separate
disposable trial is needed for this private video-only driver. The
continuous Export path retains its own preflight and fallback rules.

Use `check_joins.py --recipe svt-av1-offline` with the same trusted
tools as above. Its 22 independent controls and 51-shot sequence use
33–40 pictures per group. Compare packets and decodes for the original,
trimmed, shifted and chroma-edited shots. The JSON records whole driver
wall and child CPU time including startup, encoding, mux and sync.
It excludes decoding and cannot isolate startup cost. A mixed run
includes repeated shots and cannot stand in for cold throughput.

Unmeasured. Hold on any wrong hit, changed configuration or decoder
disagreement. Compare cold independent sessions against continuous
quality export separately. Hold above 3% extra bytes or 5% extra CPU.

### Measuring the actual CLI pipe

For the [raw encoder comparison](#raw-encoder-comparison), use
`--recipe pipe-svt10`, `pipe-libaom` or `pipe-kvazaar`. Also supply
`--driver /absolute/path/to/helper_link`, `--helper /absolute/path/to/ENCODER`
and `--helper-sha256 HEX`. The programs are respectively `SvtAv1EncApp`,
`aomenc` and `kvazaar`. This measures an independent low-delay CLI
session. The FFmpeg library and shared-memory recipes remain separate.
Supply interior editorial picture numbers with e.g. `--cuts 39 90` for
a 120-picture, 30 fps master. Each shot must fit the two-second key
limit. The Craft controls retain their own native key cadence. The
candidate must decode with exactly the requested sync map. Receipts
describe requested low-delay CBR for SVT and libaom or the target
bitrate for Kvazaar. No splitting a long input at fixed times. Each repetition starts a fresh
driver and must report the exact pinned route, rate, geometry, count
and zero reused frames. Preserve both executable hashes. Include staging
and file sync in the driver time. Hold on a mismatched pin, fallback,
unstable output or a missed quality gate. Independent validation of
effective settings and whole Export is still required.
