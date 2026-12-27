# Comparing installed libaom and Kvazaar with the built-in encoders

**Unmeasured.** This offline gate reads measurements supplied by the experimenter.
It does not run the encoders, verify a decoder or select a default.
See [installed software encoders](opus-software.md) for the Linux CLI routes.

## Hypothesis and disproof

Dense 4K AV1 may leave enough work in the encoder for realtime libaom to
save whole-export time. Test fast Kvazaar separately against current HEVC
including its existing shortcuts. Count both processes, the trial, conversion,
transfer, rendering, audio, drain, mux and publication. Compare actual video
payload at equal decoded quality. A candidate that is slower and larger on
the same scene and plane loses that regime.

For a quick upper bound, time the same pipeline with a free video encoder,
preserving all other work and dependencies. If the remaining critical path
exceeds 10% of today's time, even a free encoder cannot deliver 10× there.
A short trial alone cannot do it either. On a single-group movie of at least
two frames the old trial cost at most ten pictures. Even if each picture
cost the same and everything else were free, replacing ten trial pictures
with two gives at most (10 + 2) / (2 + 2) = 3× for that case. A one-frame
movie under that model tops out at (10 + 1) / (1 + 1) = 5.5×. The actual
startup and key picture costs need measurement.

A movie ending before its second key deadline tests only the first one or
two pictures at the requested period. Longer jobs still test two keys at a
shortened period. The live key spacing and sequence checks stay active.
Kvazaar must supply the same VPS, SPS and PPS as the trial on its first IDR
and every later IDR. Disagreement ends the job before a mismatched sample
can reach the MP4 track. A build that changes sets with the period can
therefore fail after opening. Retain the old destination and record the
failure, even if an independent decoder tolerates the mismatch.

## Evidence for each experiment

Use a single export build and machine. Run once per provider with a separate
manifest. The baseline runs without a helper and uses the current built-in
encoder of the same codec. Pin the helper and record the actual receipt,
runtime libraries, effective controls, thread budget, system, build flags,
input versions, decoder, measurement method and complete scene list in the
paired experiment manifest. Keep rate control in bitrate mode. Record the
actual video sample bytes excluding the container and audio. Keep total file
size, bitrate compliance and peak process-tree memory as separate evidence.

Use the same pre-encode I420 frames, dimensions, timebase, frame count, key
period, colour, audio, render path and cache policy on both sides of a case.
Hash the case manifest containing these invariants, excluding encoder choice
and sweep target. Require fresh cold exports with no retained result hits.
Alternate baseline and candidate, five times per point. Use the same
repeatable video payload and quality for the five timings or hold the point
and investigate variability. Include every planned point, including failed
attempts in the experiment record. Do not cherry-pick successful exports.

The producer may mark a row `verified` only after independent decode and
verification of actual provider, picture order and count, duration, seek at
keys, colour and range, bit depth, metadata, audio sync and rate intent. A
fallback, crash, timeout, wrong input or failed control invalidates that
sweep. Measure per-plane PSNR from pooled squared error against the common
8-bit reference in the same code range. Check worst frames, temporal dips,
text edges, structural quality and fault preservation separately. These
conditions and the hashes are attestations by the experimenter. The tool
checks identity consistency and arithmetic only.

| Case labels | Regime and way to disprove the gain |
| --- | --- |
| `demo`, `title`, `cards` | Mixed and static graphics. Include cuts, coloured text and held backgrounds. Small files can expose overhead and chroma loss. |
| `moving`, `footage` | Sustained motion and noisy camera detail. Look for rate overshoot, temporal dips and CPU contention. |
| `heavy` | Effect-heavy composition. The remaining render path can rule out an encoder-only gain. |
| `cards4k`, `moving4k`, `footage4k` | Separate UHD static, motion and footage runs. Include pipe traffic, memory pressure and tail latency. |
| `short` | A single group. Charge startup and the full trial. Also exercise one-frame and key-period boundaries separately. |
| `alpha`, `10-bit`, `odd` | Distinct negative controls. Require explicit refusal before submission with no conversion to fit the helper. Never count fallback as helper throughput. |

## Offline input

The binary lives in the standalone `helpers/software` package. Supply one
headerless TSV on stdin. Commit and SHA-256 fields use full lowercase hex.

```text
software-bd aom-av1 HEAD RT8_MANIFEST_SHA256 < rt8.tsv
software-bd ffmpeg-aom-rt8 HEAD PIPE_MANIFEST_SHA256 < pipe.tsv
software-bd ffmpeg-shm-rt8 HEAD SHM_MANIFEST_SHA256 < shm.tsv
software-bd aom-av1-rt10 HEAD RT10_MANIFEST_SHA256 < rt10.tsv
software-bd aom-av1-rt10-loop HEAD LOOP_MANIFEST_SHA256 < loop.tsv
software-bd aom-av1-good6 HEAD GOOD6_MANIFEST_SHA256 < good6.tsv
software-bd kvazaar HEAD MANIFEST_SHA256 < hevc.tsv
software-bd ffmpeg-x265 HEAD MANIFEST_SHA256 < hevc-pipe.tsv
```

Each positive row has 16 tab-separated fields in this order.

```text
head  manifest_sha256  scene  case_sha256  encoder  verified  kbps  video_bytes  psnr_y  psnr_u  psnr_v  us1  us2  us3  us4  us5
```

Run each [FFmpeg transport](ffmpeg.md) separately. Pin the executable for that
transport and the libraries it loads for the full sweep. Never mix pipe and
shared-memory rows, including refusal controls.

Use `craft-av1` and exactly one libaom recipe per report, or `craft-hevc` and one of `kvazaar` and `ffmpeg-x265`.
The 8-bit HEVC pipe needs paired target lists and at least half-span overlap.
Use a separate native-depth reference for `ffmpeg-x265-10`.
The helper ID must match the selected recipe, including refusals. Run the
AV1 comparisons on the same pinned executable and common cases.
Never choose the fastest recipe separately at each rate. A build can
reject a setting or apply a different speed internally. Confirm effective
settings separately before marking any row verified.
Times are integer microseconds for whole exports. Negative rows contain
only the first six fields, with the selected helper in field five and
`declined` in field six. Every case needs its own digest. A positive case
must keep its digest across both encoders and all rate points.

### Screen-content experiment

Use each [screen recipe](opus-software.md#screen-content-tuning) in a
separate ordinary promotion run against Craft AV1. To isolate the tune,
also run the same-speed comparison below on the same build. Pin the same
binary, libraries and thread budget. Record each automatic decision in
the manifest and use the automatic recipe ID even on default-tuned
scenes. A fallback to another helper invalidates the row.

```text
software-bd --screen-control aom-av1-rt8-screen HEAD MANIFEST_SHA256 < screen8.tsv
software-bd --screen-control aom-av1-rt10-screen HEAD MANIFEST_SHA256 < screen10.tsv
software-bd --screen-control aom-av1-good6-screen HEAD MANIFEST_SHA256 < screen6.tsv
software-bd --screen-control aom-av1-rt10-auto HEAD MANIFEST_SHA256 < auto10.tsv
```

The control is respectively `aom-av1`, `aom-av1-rt10`, `aom-av1-good6`
and `aom-av1-rt10`. Use the quality-only input and tools below, appending
five positive whole-export times in microseconds to every positive row.
Keep the same six-field refusals. Exclude offline decoding and scoring
from the cold times. Confirm that the measured output represents all
five repeated runs.

```text
head  manifest_sha256  scene  case_sha256  route  verified  kbps  video_bytes  width  height  frames  reference.i420  decoded.i420  us1  us2  us3  us4  us5
```

Integrate median time and bytes at equal quality for each of five
metrics with all AV1 pairing and overlap rules. For each of `title`
and `cards`, require at least 1.3× speed at matched VMAF. If either
scene misses on a complete corpus, kill the speed hypothesis regardless
of byte savings. A slower and larger result on any metric also
kills it. Both graphics scenes must qualify with no positive BD-rate
or slowdown anywhere, including local fitted penalties, to emit
`CONTROL` (exit 0). Otherwise hold.
This comparison cannot promote an encoder. Inspect saturated colour
edges and glyphs independently and run the ordinary Craft AV1 gate.

### Loop experiment

For `aom-av1-rt10-loop`, use the shortest admitted two-group job for
`short` on both sides. Also require refusal of a one-group request and
of a job one picture short of two groups. Keep the regular single-group
control for the other recipes. Separate the continuous realtime 10
control from the comparison against Craft AV1.

Test an exact loop of 20 groups, then change only the final chroma byte
in the third group. Verify the restart, each sync sample by independent
seek, picture count, timestamps, audio duration and actual bitrate. Also
force an oversized first group, a nonrepeating clip and a partial tail.
Report the actual number of replayed pictures even when zero.

For the sparse seed comparison, use an identical pinned libaom build
and the same render path with the old whole-picture seed and the new
block store. Include 30 distinct positions of a small moving title on
a fixed 3840×2160 background. Repeat with a matte edge, motion blur,
a moving adjustment and a periodic expression. A single dense footage
cut or nonperiodic expression can defeat the proof. Record seed
admission, charged input bytes, retained submissions, replayed frames,
tail restart, peak memory and cold time separately. A retained input
alone saves no guaranteed encode. Also check a 66×66 frame for changes
in the final partial block of each plane. Compare against the same
group boundaries with fresh encoding, including the rebuilt prefix.
A new replay hit can change rate history relative to the old continuous
tail. Repeat the quality comparison against ordinary realtime 10.

At 20 groups, a 10× result would require the original per-group
encoder cost to be at least 18 times the other work, even if trial and
restart were free and proof cost were negligible. Compare cold totals.

## Decision

For each scene and each of Y, U and V, order each encoder's points by
requested kbps. Require strictly increasing actual bytes and PSNR. Flat,
infinite, non-monotone and undersampled curves hold. Plan enough sweep
points for at least four on **each** side inside the common quality range.
For AV1, the two target kbps lists must also match within each scene and
the common interval must cover at least half of each encoder’s measured
PSNR span per plane. This conservative screen rejects four points crowded
into a tail. It cannot detect points omitted from both sides. Check the
planned sweep against both reports and inspect the printed dB
intervals against the intended delivery range.

Integrate shape-preserving cubic Hermite curves for log video bytes and log
median time over that interval, without extrapolation. BD-rate is the
exponentiated mean log byte difference (candidate minus baseline), minus
one, expressed as a percentage. Speed is the exponentiated mean log time
difference (baseline minus candidate). Equal duration makes the byte ratio
the rate ratio. Weight scenes equally within each plane and report both the
geometric mean and worst case. No aggregate is issued for partial coverage.

* **KILL** (exit 2) flags a slower and larger matched-quality scene on any
  one plane. Inspect the scene rows to identify that regime.
* **HOLD** (exit 1) covers invalid input, incomplete evidence and tradeoffs
  outside the numerical budget.
* **PASS** (exit 0) uses the stricter [software trial](software.md) budget
  for these supported cases. Every plane needs geometric mean speed at
  least 3×, no scene slower than baseline and no positive scene BD-rate.
  The three refusals are required and excluded from the means. This result
  alone cannot qualify a provider for release or general format coverage.

### Checking for a local regression

A good average can hide a loss at a delivery quality. For every scene
and metric, `software-bd` also prints the largest fitted rate difference
and its quality. Timed comparisons print the minimum fitted speed and
its PSNR. The two extrema can occur at different qualities. Check each
claimed regime separately. A 10× mean with a 2× minimum rules out a
uniform 10× gain on the fitted interval.

The tool splits the overlap at every knot from either ladder. On each
piece it checks both ends and all interior stationary points of the
cubic log ratio. A positive local rate penalty or a local slowdown
beyond 1e-10 in log ratio blocks PASS even if the mean meets budget.
Existing KILL rules take precedence. A HOLD identifies where to add
paired measurements. Interpolation alone cannot prove a loss between
samples. Keep all original points and recheck the expanded sweep.

For example, at 30, 31, 32 and 33 dB, synthetic byte counts of
100, 200, 400, 800 versus 99, 199, 210, 790 give −21.83% BD-rate.
The candidate costs less at every knot, yet the fitted penalty reaches
+11.67% near 30.575 dB. Check that region before choosing a preset.

The separate SVT and rav1e tools report fitted extrema for diagnosis
only. SVT keeps its own budgets. The rav1e screen times just the encoder.

## Quality-only comparison for two named routes

Use this mode to screen byte-changing experiments before spending time on
a cold speed sweep. It runs the metric tools offline. It makes no speed
decision and leaves the original promotion gate above unchanged.

From the repository root, with operator-supplied FFmpeg (including
`libvmaf`, `colorspace` and PNG support) and JPEG XL `ssimulacra2` on PATH,
run the following command with your two actual route identifiers.

```sh
cargo run --manifest-path helpers/software/Cargo.toml --bin software-bd -- \
  --quality baseline candidate "$HEAD_SHA" "$MANIFEST_SHA256" < quality.tsv
```

Each headerless TSV positive row has these 13 fields in order.

```text
head  manifest_sha256  scene  case_sha256  route  verified  kbps  video_bytes  width  height  frames  reference.i420  decoded.i420
```

Use the same ten scene labels and six-field candidate refusal rows as
above. When either route is `craft-av1` or a listed AV1 recipe, the two
requested kbps lists must match within each scene, including direct
`ffmpeg-aom-rt8` versus `ffmpeg-shm-rt8` comparisons. Measured payload
sizes may differ. Each of the five metrics needs four points per side in
the shared interval, covering at least half of each side’s measured span.
Use the actual route IDs. Two arbitrary labels give the scorer no codec
information.

The three 4K labels denote 3840×2160 UHD. Both routes need the
same immutable pre-encode reference path, dimensions and frame count
within each scene. Use regular files containing tightly packed, opaque,
even-sized, 8-bit I420 with limited-range BT.709 colour. Decode into
presentation order with no frame-rate conversion. Use paths relative to
the working directory or absolute paths.

Both `--quality` and `--screen-control` now require a native frame record
alongside **each** raw file. Append `.ffprobe` to its name, for example
`decoded.i420.ffprobe`. Capture the record from the corresponding source
or movie before stripping timestamps or converting pixels. For each
source set `movie` and `raw` to its native and I420 paths and run

```sh
ffprobe -v error -select_streams v -of compact=p=1:nk=0 \
  -show_entries 'stream=width,height,pix_fmt,time_base,duration_ts:frame=width,height,pix_fmt,pts,duration,pkt_duration' \
  "$movie" > "$raw.ffprobe"
```

For original raw renders, have the producer emit the same compact records
from its actual frame clock and format. Probing a headerless file with
dimensions and fps copied from the comparison row cannot verify them.
Keep both records and their hashes in the experiment manifest.

The scorer checks one native `yuv420p` stream per file, every frame's
dimensions and precision, exact frame counts and raw byte lengths. Each
frame needs integer PTS and positive duration in stream ticks. Use
`pkt_duration` for older probes. Frames must be contiguous and any reported
stream duration must match their sum. The two presentations must start
together and agree at every boundary, including the last frame's end.
Different time bases are compared exactly. Missing or conflicting
evidence holds the comparison before scoring, even for equal byte counts.

The experimenter still attests to file and record provenance, hashes, declared video
bytes, route, colour and decode correctness. Include the exact tool
builds, filter settings and reference digests in the manifest. Run only
on trusted local experiment inputs. Budget temporary space for two PNG
sequences at one sweep point, especially for UHD.

* Y, U and V use all samples in each plane, pooled before converting
  mean square error to dB with peak 255. A lossless plane holds the run
  because infinite PSNR cannot define an ordinary curve.
* VMAF uses native-resolution distorted then reference frames with
  `vmaf_v0.6.1`. The arithmetic mean requires every index exactly once.
  This fixed model is a consistent comparison, not a UHD viewing study.
* SSIMULACRA2 uses reference then distorted RGB PNGs after the same
  BT.709 to sRGB conversion on both sides. Average the signed frame
  scores. Neither perceptual metric substitutes for the chroma checks.

The line `spatial PNG pairs scored M/N` counts actual SSIMULACRA2 calls
for N displayed frames. During the PSNR read, the tool compares adjacent
reference **and** decoded I420 frames byte for byte. An exact pair shares
its per-plane squared errors and its spatial score with the preceding
pair. The score still contributes once per displayed frame, in order.
Only the PNG branches skip duplicates. VMAF always sees the full timeline,
including changes on either side of a hold. Keep both files immutable
throughout the measurement, including the second read by FFmpeg.

Two alternating pairs take at most 48 MiB before FFmpeg starts. Larger
frames or allocation refusal use the ordinary streaming scan. After 32
separate holds the tool emits all further runs individually to bound the
filter expression. Budget for the full PNG sequences on moving footage.
The count measures work avoided in offline scoring, not export throughput.

The report prints the five scores per point, then the shared interval
and BD-rate per scene and metric. Use raw quality axes and the same
overlap and monotonicity requirements as above. **KILL** (2) flags any
positive BD-rate beyond 1e-10 in mean log ratio, even if other scenes
win. **HOLD** (1) covers local rate penalties, insufficient evidence,
tool failures or invalid input. **PASS** (0) needs complete coverage with
no regression. Check temporal outliers separately before promoting a route.

For a live reference check, build the binary with `cargo build --manifest-path
helpers/software/Cargo.toml --bin software-bd`, then run
`python3 helpers/software/tests/quality_reference.py`. It compares the
original three-frame signal and a 30-frame sequence with a one-frame
change between two holds against direct PSNR arithmetic, libvmaf JSON
and separate SSIMULACRA2 calls for every frame. The second sequence
must use only three spatial pairs and retain all 30 temporal scores.
Each run also checks that a missing record or conflicting native timing,
geometry or precision blocks scoring with unchanged raw bytes.
Each incomplete single-point experiment must hold.

## Pinned all-intra HEVC proxies

For Linux proxy jobs with every frame independently seekable, select
`--video-helper kvazaar-intra@sha256:HEX=/absolute/path/to/kvazaar`
with `--keyint 1` and a bitrate. Supply the full hex SHA-256 of a trusted
8-bit [Kvazaar 2.3.2](https://github.com/ultravideo/kvazaar/tree/v2.3.2)
installation. The executable stays external. Its [BSD-3-Clause
license](https://github.com/ultravideo/kvazaar/blob/v2.3.2/LICENSE) does
not settle HEVC patent rights. This experiment changes encoded pixels and
bytes. Delivery recipes keep their presets.

The helper requests ultrafast, closed groups, repeated parameter sets,
a worker limit and no encoder PSNR pass. With multiple workers and pictures
it permits one extra picture in flight. The trial uses the first one or two
synthetic pictures and the same overlap policy. A predicted access unit,
missing sets at an IDR or a change from the trial sets fails the job.
As with the other routes, verify the chosen provider in the receipt.

Run `software-bd kvazaar-intra HEAD MANIFEST_SHA256` on the promotion TSV
above. Use route IDs `craft-hevc-intra` and `kvazaar-intra` exclusively.
Both exports must request a key interval of one and pass an independent
seek and decode comparison at **every** picture. Record the actual encoder,
key interval and probe evidence in the manifest. These remain producer
attestations. The gate holds mismatched target ladders and kills any
scene or plane above +10% BD-rate even when faster. The zero-regression
and 3× promotion criteria still apply. Use the quality-only mode separately
for the same two routes. A 10× claim needs measured cold whole-export
results, including the trial, for each claimed regime.

To check the elementary stream separately, run the Linux `hevc_parallel`
example with the trusted executable path, a new empty output directory and
`--intra`. Then run `bash helpers/software/examples/check-hevc-intra.sh DIR`
with that directory. This needs FFmpeg, ffprobe and GNU coreutils. It
compares six individual decodes to continuous decoding per case and checks
colour, geometry and motion for a single worker, overlapping pictures at
1026×514 and 3840×2160. It measures neither MP4 publication nor speed.

## Fixed-QP held titles and cards

Select `--video-helper kvazaar-holds@sha256:HEX=/absolute/path/to/kvazaar`
with `--rate-control quality --video-quality N --keyint 1`. This Linux
experiment uses the built-in HEVC quality-to-QP mapping. It disables
bitrate control, fixes the intra offset at zero and requests ultrafast.
The host checks the trial IDRs and the exporter checks every output slice
for the requested luma QP. Parameter sets allowing local QP changes are
ineligible. Matching QP alone makes no promise about decoded quality.

The host keeps one complete input and can retain a second state for
blinking titles, alternating cards and two-pose loops. The extra state
must fit 16 MiB including the input planes and MP4 sample capacities.
When process or stage accounting is enabled, a failed reservation leaves
one slot. The exporter never waits for a second slot. This cache belongs
to one request and one fixed QP.

Both live allocation identities are checked before any full comparison.
Different owners require equality of every Y, U and V sample. Each new
IDR must carry the trial parameter sets before conversion to MP4. A hit
copies that converted sample with fresh timestamps, preserving every
seek point, clock check and slice QP check. There are two single-picture
starts initially. Every 16 exact hits earns one more start, up to two in
reserve. A miss with none left streams that picture and all remaining
frames in one process. The all-intra bitrate recipe never reuses a packet.

For a 300-picture A/B alternation that fits, expect 298 reused IDRs after
drain and two live encodes. Include two trial pictures in the work count.
For A/B/C with three distinct pictures, expect a fresh continuous suffix
starting on C and zero reuse. Compare independent decodes at every frame
against fresh same-QP inputs. Change the final chroma byte, alternate
separately allocated copies and deny the extra slot. Include starts,
rendering, plane comparisons, packet copies, output validation, audio and
mux in cold timings. Neither the work count nor the hit count establishes
a wall-time gain. All two-state results are unmeasured.

For `software-bd kvazaar-holds HEAD MANIFEST_SHA256` the two route IDs are
`craft-hevc-holds` and `kvazaar-holds`. Use the same quality settings
on both sides. Column seven holds the requested **quality from 1 to 100**
for these two routes, including in the quality-only comparison. Choose
distinct mapped QPs across the sweep. Keep actual video bytes in column
eight. The same corpus, controls and all-intra rejection criteria apply.
Both all-intra promotion comparisons require a common interval covering
at least half of each measured quality span as well as four points from
each curve. Inspect every decoded IDR at scene boundaries and compare
held runs against fresh encodes at the same QP before trusting a speedup.

## Screen graphics and closed segments

Both experimental Linux HEVC recipes take an installed, pinned Kvazaar
executable, bitrate mode, opaque even-sized 8-bit Rec. 709 I420 and a key
interval in frames. The default remains unchanged. Example selections for
a 30-frame segment follow.

```text
--video-helper kvazaar-screen@sha256:HEX=/usr/bin/kvazaar --keyint 30
--video-helper kvazaar-screen-loop@sha256:HEX=/usr/bin/kvazaar --keyint 30
```

The [2.3.2 interface](https://github.com/ultravideo/kvazaar/blob/v2.3.2/README.md)
offers transform skip, integer motion search and a single reference.
[Research on transform skip for graphics](https://downloads.bbc.co.uk/rd/pubs/whp/whp-pdf-files/WHP244.pdf)
motivates trying this combination on hard edges and integer scrolling.
It can lose fine gradients and subpixel movement. This is Main-profile
screen tuning. It does not implement HEVC SCC palette coding, intra block
copy or gradual refresh.

Each segment starts with a full IDR and identical VPS, SPS and PPS.
The host verifies the exact cadence and configuration, including after
a restart. Only the track configuration carries those parameter sets in
MP4. Every segment uses presentation order. The continuous route encodes
every frame in one live process. The loop route targets exact repetitions
of the first closed group within one export. It needs two complete groups
of 2 to 300 frames. It does not reuse files from other exports.

The loop route retains the first input plus changed 128-byte blocks of
each subsequent input relative to the first. The group gets 24 MiB for
picture data, including block positions. A patch over one eighth of a
picture or a group payload above the smaller of 8 MiB and the group's
rate budget disables reuse. Every repeated group must match all three
planes byte for byte before any packet escapes. A mismatch or partial
last group starts one fresh process at that group's boundary and rebuilds
any matched prefix. Rate control restarts there. Report the receipt's
actual replayed groups and frames, including zero. Check average and
per-segment rate, especially around the restart.

For a synthetic comparison use the [parallel example](hevc-parallel.md#compare-size-and-independently-decoded-psnr)
with final argument `require-screen` in a fresh directory. It compares
ordinary and screen Kvazaar, checks the PPS transform-skip flag and
compares the independently decoded tail with continuous decoding.
The same size, worst-frame and pooled plane guards apply. This exercises
the encoder recipe only. Separately seek into every replayed MP4 group,
compare with continuous decode and include edits to the last chroma byte,
a moving cursor, dense motion and a short final segment.

```text
software-bd kvazaar-screen HEAD MANIFEST_SHA256 < screen.tsv
software-bd kvazaar-screen-loop HEAD LOOP_MANIFEST_SHA256 < screen-loop.tsv
```

Use separate manifests versus `craft-hevc` with paired bitrate targets.
Every plane needs four points per curve in the intersection covering
at least half of each quality span. Apply the full scene and refusal
matrix above. For the loop route use two groups of two frames for
`short` and exercise smaller refusals separately. Also compare the two
screen routes directly to isolate replay cost. With 600 frames, period
30 and a ten-picture trial, a perfect loop cuts 610 picture encodes to
40. This is a work count only. Startup, rendering, comparisons, packet
copies and publication can erase the gain. All screen results are
unmeasured.

## Single-clip PSNR diagnostic

Use this screen to investigate a size or decode change before collecting the
full corpus. It needs no perceptual executables. Run once per scene and codec.

```sh
software-bd --psnr-screen WIDTH HEIGHT FRAMES reference.i420 < pair.tsv
```

Each tab-separated row holds an increasing sweep index, baseline bytes,
baseline decode path, candidate bytes and candidate decode path. Use actual
positive byte counts with the same framing convention on both sides. Supply
independently decoded 8-bit planar I420 in presentation order, exactly the
same geometry, duration and color interpretation as the source. Verify the
stream identity, alignment and byte counts separately. Keep every point in
sweep order. Aim for at least six levels to leave four inside each overlap.

The point columns are arm, index, bytes and pooled Y, U, V PSNR in dB.
Positive BD-rate means more candidate bytes at equal PSNR. Positive worst
loss means lower candidate PSNR at equal bytes anywhere on the fitted
overlap, including between samples. Exit 2 flags either regression on any
plane above numerical tolerance (1e-10 in rate ratio or dB). A reversed quality
ladder holds that plane while other planes can still flag a regression.
Exit 1 holds incomplete evidence when no regression was established.
Exit 0 clears this diagnostic alone. It cannot establish perceptual parity,
speed, corpus coverage or eligibility for a default.
