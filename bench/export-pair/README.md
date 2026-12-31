# Paired CPU exports

The same small Rust caller runs `effectcraft_export::export` on two archived source trees. The benchmark uses the queue job API with strict footage, no GPU or audio, fresh caches, and a real movie file. This excludes application startup and the CLI parser from the export clock. The runner records process time separately. The CPU timer and peak RSS include project construction. Times for render and encode can overlap.

The procedural scenes are original. The demo uses each tree's own attributed intro. The synthetic footage callback generates moving texture in memory and excludes demux and decode. The 40-layer scenes share placement and artwork. Five layers become levels adjustments for the adjustment test. The nested scenes put five small moving solids in separate mostly empty precomps. The hidden and exposed cases differ by one opaque cover over 20 animated blurred solids. Raw MOV cases include actual packing and disk writes.

## Reproduction on Linux

Use two fresh archives of the desired revisions, with the same toolchain and release profile. Apply any required build repairs independently and record their patches. The harness lives outside the workspace so its source can be identical on both sides. Stage it in the existing apps glob in each archive. Cargo will add its package to the archive's lockfile. Inspect the diff for any other changes. Use a separate target directory for each source tree to avoid stale artifacts from archive timestamps.

```sh
# From the checkout containing this driver. Set BASE and HEAD to the absolute
# paths of the two extracted source trees. OUT must be a new directory.
mkdir "$OUT"
for side in base stock; do
    tree="$BASE"
    if [ "$side" = stock ]; then tree="$HEAD"; fi
    mkdir "$tree/apps/export-pair"
    cp -R bench/export-pair/Cargo.toml bench/export-pair/src "$tree/apps/export-pair/"
    cp "$tree/Cargo.lock" "$OUT/$side.lock.before"
    (cd "$tree" && cargo build --offline --release -j1 -p export-pair \
        --target-dir "$OUT/target-$side" --message-format=json-render-diagnostics) \
        > "$OUT/$side.artifacts.jsonl" || exit 1
    cp "$tree/Cargo.lock" "$OUT/$side.lock.after"
    cp "$OUT/target-$side/release/export-pair" "$OUT/$side"
done
python3 -B bench/export-pair/test_compare.py
python3 -B bench/export-pair/run.py "$OUT/results.jsonl" "$OUT/base" "$OUT/stock"
python3 -B bench/export-pair/compare.py "$OUT/results.jsonl" base stock
```

For the H01 Linux noise screen, append `--host-counters` to **both** commands
that use results.jsonl. The runner reads aggregate CPU ticks from /proc/stat
and swap pages from /proc/vmstat immediately around each process, outside
the measured interval and before decoding. Each successful row records
`host_delta`. Guest ticks already count toward user and nice time.

The comparator screens both binaries whenever any selected row has counters.
The option also rejects wholly uninstrumented receipts. One launch above 3%
steal, any swap in either direction, missing or negative counters, or zero
total ticks withholds the case and the suite aggregate. Preserve the receipts
and investigate pressure before repeating the full set. Host totals cannot
distinguish external swap from candidate pressure or detect every short stall.
This screen does not establish control drift, balanced blocks or a cold CLI
speedup. Compare stock 0.27.1 (`2a24a6de4`) and stock fork separately from
patched builds and record both source revisions alongside binary hashes.

Use Python 3.11 or newer and FFmpeg with ffprobe. The default run alternates order across three repetitions, four Rayon threads, 21 cases. Add `--full` to both commands for 1920×1080 in the first twelve cases. Matte runs span 24 frames to include full coverage and then edge motion. The nine other scenes in this group run four frames by default and twelve with `--full`. Use `--codecs-only` on both for the compressed subset. Keep any patched codec binary separate and verify its actual craft-video compiler-artifact manifest path before including it. Keep the machine free of builds during timing.

The comparison reports median paired job wall ratios and maximum RSS per side. It requires all repeats, stable binary identity, matching geometry and native pixel format, matching decoded hashes for every frame, and motion except in the covered control. Changed compressed outputs require separate quality analysis. The comparison withholds speedups for those cases. One repetition is a screening result only. File equality is stricter than decoded pixel equality. Neither establishes correct presentation timestamps or colour metadata.

The final rows give equal weight to each requested case. For job wall time,
process wall time and peak RSS, divide baseline by candidate inside each pair,
take the median per case, then report the geometric mean and the smallest
ratio with its case. Values above one favour the candidate. The two MiB
columns separately show maximum peaks. A missing or rejected case withholds
all aggregates. Runs below five pairs are screens. Keep compressed-only and
full-corpus summaries separate.

## Shadow check for repeat exports

Run this opt-in check with one EffectCraft CLI build and two fixed projects containing
the same length composition and a visible picture edit. Supply the coded size and
frame count. Keep external media unchanged throughout the run.

```sh
python3 -B bench/export-pair/repeat_shadow.py "$CLI" seed.ecproj edit.ecproj --comp Main --size 1920 1080 --frames 60
```

The check renders silent CPU H.264 movies in a temporary directory. For each project
it compares a fresh export with the first export into a shared private cache and an
unchanged repeat. It requires identical decoded pictures and file hashes, zero
encoded frames reused on the first export of each version and full reuse on both
repeats. A mismatch reports the first zero-based frame index when pictures differ.
Every movie must have a readable stream inventory and no audio track, even
if all exports contain identical audio. Picture comparisons cover the first
video stream. This checks one cache history and makes no speed claim.

Every identity audit pins the CLI executable by SHA-256 before and after
each export, including fresh controls (12 full reads for six exports).
A changed or unreadable binary fails the run. This cannot detect a swap
reverted between reads or attest shared libraries or external tools.

Add `--identity-shadow` to audit predictions keyed by project SHA-256 and
composition name within this fixed build and recipe. Each of the four cache-enabled renders
counts once. Missing or changed prior keys decline. Equal keys must match
the previous validated movie and the fresh control in both pixels and bytes.
A wrong picture fails even on a decline and the error includes cumulative
counts. Predictions never control cache use. The audit hashes the project
before and after every render, including fresh controls (12 reads for the
six-render history). A persistent edit during export or a different project
digest from the corresponding fresh control fails the run even if the movie
matches. It also hashes each MP4 before and after decoding to reject a
persistent replacement between picture and byte checks. This adds one full
movie read per export. The audit retains one prior set of frame hashes.
It cannot detect an edit reverted between reads or attest external media,
so it cannot authorize reuse.

Add `--sealed-track-audit` to include the identity check and audit the last
validated silent MP4 before each cache-enabled render. The first render has
`no_prior`. A different project declines as `project_changed`. For equal keys
the audit rereads the prior movie and counts `unreadable`, `bytes_changed`
or `eligible` against its recorded SHA-256. Each row records one reason.
Eligibility describes this file check only. It cannot authorize replay or
attest the internal packet cache. Even a missing movie leaves the identity
prediction and fresh control checks in force. No movie is supplied as input.

Add `--watch-media FILE` once per external source that must stay fixed.
This enables the sealed track audit and hashes each listed file before and
after every render against its first SHA-256 (12 full reads per file in the
six-render history). Unreadable or changed files fail the run. A successful
report counts distinct supplied paths in `watched_media`. Supply paths as
seen from the harness working directory. The check cannot discover project
dependencies or detect changes reverted between reads.

To test two compositions in one unchanged project, omit the revision path
and supply `--switch-comp` with a distinct name. Both compositions must have
the requested size and frame count and differ visibly. For example,

```sh
python3 -B bench/export-pair/repeat_shadow.py "$CLI" seed.ecproj --comp Main --switch-comp Alternate --size 1920 1080 --frames 60
```

This includes the sealed track audit and records both names in `compositions`.
The project digest must stay fixed before and after each export. The `edit` row must
decline with `comp_changed` and reuse zero frames. Both unchanged repeats must
hit fully. Project overwrite options cannot be combined with this check.

Use `--same-path-edit` for self-contained projects. It includes the sealed
track audit and copies both revisions in turn to one temporary project path.
This tests whether saving over a cached project incorrectly replays old frames.
The inputs remain untouched. Relative media paths may break in the temporary
directory. The report includes `same_path_edit: true` and the same four seal
decisions. The edit must miss and its repeat must hit.

Use `--preserve-mtime` with equal-length self-contained projects to challenge
a cache keyed by path, size and modification time. This includes
`--same-path-edit` and also works with `--undo-redo`. Each overwrite restores
the temporary seed's modification time. The probe fails if size or mtime
differs before any render. A successful report adds `preserve_mtime: true`.
This tests project overwrites only. Change time (ctime) can still differ.

Use `--undo-redo` to include `--same-path-edit` and then restore the seed
and the edit in turn at that same path. Both versions must still fit in the
cache. Each restoration must reuse every frame and match its own fresh
control in pictures and bytes. The single-prior shadow declines both times
because the preceding version differs. Expect six audit decisions in total,
including three `project_changed` declines. The two extra movies and project
copies are temporary. The report includes `undo_redo: true`.

## Diagnosing a changed Main10 sample

Keep the exact comparison above intact. Build the caller with its `reference16` command on the baseline. That command uses the CPU renderer directly at project depth 16 bpc. It writes the background as three little-endian floats, then each frame's premultiplied float RGBA array and its dithered legacy RGBA8 array. Both are before encoding. The 640×360 moving case has a full background. The separate alpha case checks coverage before packing.

```sh
export RAYON_NUM_THREADS=4
"$OUT/base" moving reference16 640 360 6 "$OUT/moving.f32"
"$OUT/base" moving main10 640 360 6 "$OUT/base.mp4"
"$OUT/stock" moving main10 640 360 6 "$OUT/stock.mp4"
python3 -B bench/export-pair/main10.py "$OUT/moving.f32" "$OUT/base.mp4" "$OUT/stock.mp4"
```

The diagnostic requires NumPy. Check the per-frame SHA-256 list against the timed runs. The script validates the stream tags and decodes native 10-bit planes. It composites float pixels over the composition background, converts to limited-range BT.709 in double precision, averages each 2×2 chroma cell and rounds once. It reports full-scale PSNR (peak 1023) per plane against that reference and against the 8-bit intermediate. The aggregate uses pooled square error. This is a single operating point. A smaller error on this witness cannot establish rate-distortion performance over other material.

## Long motion census

Build a fresh caller as above. This optional Linux diagnostic needs NumPy, FFmpeg and ffprobe. It runs the same executable twice per pair. Every child starts with all inherited `EFFECTCRAFT_*` variables removed. One arm leaves the environment clean, the other sets only `EFFECTCRAFT_TESSERA=1`. An unset variable retains features that ship enabled. It is not an all-features-off baseline. A requested switch alone cannot establish that a particular internal optimization fired.

```sh
OPENBLAS_NUM_THREADS=1 python3 -B bench/export-pair/census.py \
    "$OUT/census.jsonl" "$OUT/stock" --repeat 3 --threads 4 --cpu --with-h264
```

The default raw-only set runs 60 and 300 frames at 640×360. Narrow it with `--frames 60` or `--scenes corners scroll`. The optional H.264 pairs also compare native decoded frame hashes. Every raw frame is re-read after timing, checked against its recorded hash and compared with adjacent frames. Only a few frames need to be resident during validation.

* Two 32×32 solids reverse direction on different schedules at opposite corners. Each must uncover and cover 64 pixels per step. Fewer than 1% of 2×2 cells may change and the enclosing box must span over 80% of the image area.
* A tall procedural texture moves up two rows per frame. The entire overlapping region must match and each entering row must refresh. Three rows tests odd chroma alignment. At 2.5 rows neither two nor three rows may match exactly, and every pair of steps must shift five rows.
* Generated video must change more than 95% of all RGB pixels on every step. It excludes video file decoding.

Receipts identify the binary, requested switch, repeat, load and transition extrema. The runner alternates order and exits unsuccessfully on a broken witness or any changed decoded frame across settings or repetitions. Treat interrupted or failed sets as incomplete. Use `--cpu` for process user plus system milliseconds divided by output frames. It includes startup and project creation, and excludes validation. Never treat a contended run as evidence of speedup. Use this separate same-binary experiment only with its own runner. The two-binary comparator intentionally rejects identical executables.

Both runners accept `--cpu` and report average cores as process CPU seconds divided by process elapsed seconds. The continuous-motion census additionally rejects adjacent duplicate decoded frames, even when both settings produce the same freeze. That rule is specific to these five witnesses. Ordinary projects can contain valid holds.

## Supplementary four-binary HEVC screen (unmeasured)

The original matrix assigns HEVC only to the deep scene. Keep that mixed
corpus intact. On the fork Actions measurement runner, after staging the
same four executable artifacts and pinned generator/census used by
`codec_matrix.py`, run `python3 -u bench/hevc_matrix.py base` and
`python3 -u bench/hevc_matrix.py head` separately. Each invocation verifies
all four identities, revisions, attempt and ordered patch receipts, then
compares stock and patched encoders at one application revision. The commands
require the integrated fork harness. They are separate from the default gate
because each adds 300 whole exports. No workflow dispatch is implied.

The screen uses software HEVC Main10 quality 70 across 15 projects. It
keeps the original alpha control in the mixed matrix. Each block exports
stock, patched, patched, stock, for five complete blocks per scene. The
primary wall ratio is the median of five ratios of block totals. Receipts
also include the original pairwise time and RSS reductions. The decoder
checks native format, colour, PTS, random access and audio. Hold changed
bytes for independent quality review. A Main10 same-setting run cannot
resolve a BD-rate claim. Withhold the aggregate on incomplete evidence.
Kill below 1.5× geometric mean, and hold a slowdown over 5% in any scene.
Evaluate each revision separately. This does not exercise GPU or disk-cache
defaults and does not establish an effect across application revisions.

## Native Main10 quality curves (unmeasured)

Use the same verified movie ladder and source render for both encoder routes.
For 8-bit sweeps keep the existing [software BD protocol](../../docs/tessera/software-bd.md).
The separate `main10-bd` binary in the software helper package reuses its
curve math for a single native Main10 scene. It does not promote a route.

For example, with a 640×360 six-frame 30 fps moving reference from
`reference16`, NumPy and a libvmaf-enabled FFmpeg, use the following form.
Supply real measured movies at each target, in increasing target order.

```sh
python3 -B bench/export-pair/main10_rd.py moving.f32 "$MAIN10_BD" moving.jsonl \
  --pair 500 base500.mp4 head500.mp4 --pair 1000 base1000.mp4 head1000.mp4 \
  --pair 2000 base2000.mp4 head2000.mp4 --pair 4000 base4000.mp4 head4000.mp4
```

Four points **inside the overlapping quality range on each side** are
required on every metric. Expect to extend both ends of the sample ladder.
Keep all existing points. A flat or reversed curve, lossless plane, invalid
timeline or missing score blocks completion. The example is a short diagnostic,
not a sufficient sample for a release decision. Use only the small in-memory
reference clips for which this diagnostic was designed.

Each movie must be limited-range BT.709 HEVC 4:2:0 Main10. Rate uses video
packet bytes at common duration. Quality uses pooled PSNR on each native
plane, full-timeline VMAF v0.6.1 and the mean of the lowest ceil(N/20) frame
scores. The VMAF inputs are distorted then reference, both 10-bit. The
receipt preserves every score, movie and frame digests, reference and reducer
hashes, and the average and worst local rate deltas. Require the final
completion record. Preserve app, encoder, model/tool versions and proof of
the common source separately. Quality results never authorize a speedup.

### Hardware crossover at equal decoded quality

Run one composition per receipt. Use an independent pre-encode 30 fps I420
reference, limited-range BT.709, and a fixed project with immutable external
assets. Supply two builds of the hardware_export example with the receipt
interface in this change. Using the same executable twice isolates encoder
selection. A comparison to 0.27.1 requires an independently identified
baseline build carrying the equivalent measurement interface. The script
cannot establish source provenance from a binary hash. Keep build manifests,
driver identity, CPU policy, reference provenance and tool versions alongside
the results. Use the patched software build for a calibration comparison.

```sh
python3 bench/export-pair/hardware_rd.py /path/sw/hardware_export /path/hw/hardware_export \
  /path/main10-bd scene.ec source.i420 trial.jsonl --comp Comp --codec hevc \
  --probe nvenc-probe=/absolute/path/to/bridge --size 1920 1080 --frames 300 \
  --kbps 1000 2000 3000 4500 6000 9000 12000 18000
```

Requires NumPy, ffprobe and ffmpeg with libvmaf. Each rate runs five ABBA
blocks. The clock includes process launch, project load, probing, rendering,
encoding, finalization and exit. Hashing and independent scoring occur outside
the clock. Each arm must produce a stable movie hash at each target, so one
full decode covers all ten timed samples. Nondeterministic muxers or drivers
can yield inconclusive trials even when the pictures are valid.

The reducer interpolates median process wall time and actual video bytes on
each shared quality interval. It requires four measured points per arm inside
each interval. The five metrics are Y, U and V PSNR, VMAF and the mean of
the worst 5% of VMAF frames. A missing completion row means inconclusive.
Exit 1 with completed results holds any curve above +2% BD-rate, below 1.5x
mean speed or above 5% worst local wall regression. The tenfold flag requires
at least 10x speed throughout every interval on this scene. These are fitted
ratios of measured points. They cannot authorize automatic hardware selection
or establish independent seek, engine identity or broad-corpus performance.

### Capture on the encoder host and score elsewhere

Capture needs Python 3.11+, both measurement executables, the helper, the
project and the original I420 reference. It can run without NumPy, ffmpeg,
VMAF or the reducer. Use fresh directories, keep the reference unchanged,
and transfer the entire capture directory. Record the printed manifest
SHA-256 separately. A capture alone carries no quality verdict.

```sh
python3 hardware_rd.py capture /path/sw/hardware_export /path/hw/hardware_export \
  scene.ec source.i420 demo/capture --comp Comp --codec hevc \
  --probe vt-probe=/absolute/path/to/bridge --size 1920 1080 --frames 300 \
  --kbps 1000 2000 3000 4500 6000 9000 12000 18000

python3 hardware_rd.py score demo/capture source.i420 /path/main10-bd \
  demo/scores.jsonl --planes demo/planes --capture-sha256 "$CAPTURE_SHA256"
```

The scoring host needs the dependencies from the previous section. Budget
1.5 × width × height × frames bytes per retained I420 file, one per arm
and rate plus the original. The scoring pass verifies the capture digest,
reference, both movies per target, all twenty run records and their order.
It retains per-frame luma squared errors and signed mean errors in native
Y/U/V codes. Check signed offsets for range or conversion problems. BT.709
stream labels alone do not establish correct colour.

The same-target diagnostic compares paired luma PSNR differences. Equal
lossless frames contribute zero delta. An unmatched lossless frame makes
the target inconclusive. The VideoToolbox screen requires mean delta at
least −0.1 dB, mean of the lowest ceil(N/100) deltas at least −0.5 dB,
payload at most 1.35 times software and process speed at least 8.9×.
This screen survives a later curve refusal. It cannot override that refusal.

### Hand off raw evidence to the table builder

Follow [the table requirements](../../docs/tessera/hw-table.md). Capture
each required scene under its own name as above. Use the same exact build
and patched software control. Keep independent records of the original
encoder input, seek and drain checks, device settings readback, timestamps
including edits, range, matrix, display metadata and container checks.
Inspect the full score receipt and the device evidence. For each scene,
write `verification.json` only when those checks actually passed. Include
the full commit as `head`, `capture_sha256` of capture.jsonl, `scores_sha256`
of scores.jsonl and these boolean results, all required to be true.

- `patched_software`, `original_common_input`, `same_build`
- `colour`, `timestamps`, `seek`, `drain`, `device_readback`

Create an experiment JSON file alongside the scene directories with `head`,
`api` (the table builder's spelling) and a `scenes` object keyed by scene.
Each scene value contains `capture_sha256`, `scores_sha256` and
`verification_sha256` of the corresponding files. The operator owns these
attestations. Digests identify the evidence and cannot prove its truth.

```sh
python3 hardware_table.py experiment.json rows.tsv
software-bd --hw-table VideoToolbox "$GENERATION" "$HEAD" "$MANIFEST_SHA256" < rows.tsv
```

Use the printed experiment digest for MANIFEST_SHA256. The handoff checks
the saved planes and original, requires an unheld score receipt, and
selects the faster software and slower hardware time from each ABBA block
to provide five actual times per route. It repeats the VideoToolbox screen
with these conservative medians. Each passing VideoToolbox target uses
`vt-screened`. All other points remain in the fitted curves. A target
requires the same screen result in every required scene before its key
can be installed. The builder independently checks corpus
coverage and recomputes the curves. No command here installs a table.

Use the [corpus runner](hardware_corpus.md) to capture and score a complete
calibration sweep and report the operating points admitted by the builder.

### Reconcile the four CLI binaries in an existing matrix report

Use the gate checkout and pinned census and generator directories from
the fork's export-bench-gate job. Run from the checkout root with the
extracted report directory and exact measured head.

```sh
PYTHONPATH=census/bench:tools/bench python3 bench/matrix_evidence.py report "$HEAD"
```

The default comparison requires the 0.27.1 revision
`2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd`. The workflow default
`a7e813c8e87c8aa0e01f90034e86f9f78b7de3ec` is a different baseline.
Explicitly select another SHA with `--base` for a non-release diagnostic.
Use the five reports from one build attempt with the full patch stack enabled.
Each contrast records its own invocation ID in gate.json. Each launch carries
that ID, the scene, its zero-based slot within the scene and its arm. Keep
the original JSON order. Missing, repeated, reordered or mixed launches
invalidate the comparison. Older reports without launch IDs retain their
historical diagnostic meaning only. Do not fill in IDs after measurement.

The gate and offline reducer both require matching slider/keyed and matte
pictures, visible motion blur, and identical adjustment variants that differ
from the ungraded control. A HOLD keeps diagnostic costs where possible
and suppresses the matrix aggregate, even if both builds agree on the same
broken picture. The five alternating pairs remain a regression screen.

The reducer checks manifest identities and replays the pinned scene
validator. It compares plans, source projects, applicable media and
independent output receipts across the stock, base-codec, head-codec,
application and combined contrasts. Any prior HOLD, changed evidence or
combined median slowdown over 5% withholds the corpus aggregate. The
tenfold flag requires every direct stock-base to patched-head pair to
reach the threshold in every scene. Each contrast has five alternating
pairs. This report cannot replace the separate five-block HEVC screen
or give changed bytes matched-quality credit. Treat the artifacts as
trusted inputs from the fork job and keep the original build receipts.

### Experimental RDNA4 AV1 encoder sweep

Run `python3 amf_av1.py plan.json /tools/main10-bd trial.jsonl` with
the [hardware corpus](hardware_corpus.md) plan, using `api=amf`,
`codec=av1`, GPU and driver identity in `generation`, ≥120 frames per
scene, and at least four rates. Only the I420 references are read.
Use an isolated RDNA4 adapter and a single FFmpeg installation with
av1_amf, libsvtav1, AV1 decode, ffprobe and libvmaf. NumPy is required.
Leave room for one NV12 copy, decoded I420 and five movies in TMPDIR.

The first trial uses peak VBR without PA and an original synthetic
P010 signal. A one-code contrast reverses after six frames. It must
survive native ten-bit AV1 decode within half a code on every frame.
More than half of each bright patch must decode to code 513. This rejects
eight-bit dithering that preserves the mean using only codes 512 and 516.
This conservative test can reject a lossy encoder. Passing it cannot
establish HDR fidelity or exclude every dithered eight-bit intermediate.
AMD's [AV1 API](https://github.com/GPUOpen-LibrariesAndSDKs/AMF/blob/master/amf/doc/AMF_Video_Encode_AV1_API.md)
limits PA-dependent QVBR, HQVBR and HQCBR to eight bits.

For SDR, compare SVT preset 8 with four peak-VBR requests in forward
and reverse order. Add B2, then PA with 40-frame lookahead, then CAQ.
The JSONL reports process wall times excluding packing and scoring.
Identical ladders across adjacent AMF requests, inconsistent repeats,
encoder warnings or missing curves invalidate the trial. A complete
receipt still describes requested settings only. Confirm actual device
and prediction structure independently before attributing a gain.
Reject any positive BD-rate vs SVT, mean speed below 5× or no BD saving
vs B2 on any plane, mean VMAF or worst 5% VMAF. An incomplete receipt
is inconclusive. No result installs a calibration or changes Auto.

### Memory policy experiment (Linux x86-64, glibc)

Run `python3 memory_pack.py > copy.jsonl` for five alternating rounds of
4K NV12-sized copies into a reused private mapping, with and without a
full immediate CRC reader. The THP arms request MADV_HUGEPAGE on that
mapping. Advice can fail or succeed without promotion. AnonHugePages is
process-wide, including the source. The probe times a warm copy, excludes
first touch and does not time an export.

Run `python3 memory_pack.py /path/to/export-pair > export.jsonl` with
a binary built from this tree for the full cold CPU comparison. All arms
request the CPU row sink. Compare the system default against an 8 MiB
glibc streaming copy threshold, allocator THP advice, both, gap filling
alone, and all three. Each policy is confined to the export subprocess.
The glibc threshold applies to eligible bulk copies, not arithmetic
stores in the conversion loop. The export uses normal allocator arenas,
not the probe's explicit mapping. No kernel policy or reserved pages
are required. Loader checks reject unavailable knobs, but cannot prove
which instructions ran or which export allocations were promoted.

Five pairs per case alternate order. The summary uses the geometric
mean of median paired render-stage speedups across the full corpus
plus three 4K H.264 cases. It rejects below 1.10×, any peak RSS ratio
above 1.10 or any job wall regression above 2%. Drift in file bytes,
decoded frames or stream description aborts scoring. Inspect individual
rows for noise and route eligibility. These timings include fallback
paths. They don't measure warm project reuse, cuts-only, HW or PNG.

## Does a raw speedup survive delivery?

Pass `--delivery` to both run.py and compare.py for a small cold CPU screen.
It pairs each compressed case with the same scene, dimensions and frame
range in uncompressed MOV. Keep the exposed blur as a negative control for
the opaque cover. Compare process ratios across the two formats for a
scene. Raw still packs and writes frames, so subtracting its time from a
codec run does not isolate encode time. The suite has no warm reuse,
hardware, cuts-only or PNG path. Use `--codecs-only` only when the raw
controls are deliberately out of scope.

Use `--delivery-extra` on both commands with a separate receipt file to
cover the remaining smoke scenes in raw MOV and H.264. This keeps the
24-frame matte transitions, both cards resolutions and the generated
footage callback (no source decoder). Compare each scene at the same
resolution and frame count. A fast raw result alone cannot establish a
delivery gain. Keep the original and extended results separate so earlier
`--delivery` receipts remain comparable.

The extra columns show median process milliseconds on each side, the
minimum and maximum paired process speedup, and the largest candidate
file size divided by its paired baseline size. A size ratio above one
means growth. Compare the range with the median before interpreting a
short run on a shared host.

Add `--screen-10x` to compare.py with either delivery suite and at least
three pairs. Each compressed case gets a verdict alongside its matching
raw control. `RETEST` requires matching decoded frames within each format,
at least 10× process speedup and at most 5% growth in both peak RSS and
output bytes **in every pair**. `KILLED` lists the format and failed
checks. A changed decode withholds the aggregate even when other cases
qualify for retesting. The exit code still reports data validity, so read
the verdicts before drawing conclusions. This screen cannot establish
quality equivalence for changed pixels or rule out host contention.

## HEVC Main revision screen (H07)

On Linux run `python3 -B bench/export-pair/hevc_revision.py /absolute/path/to/export-pair > revision.jsonl`
with FFmpeg and ffprobe on PATH. This opt-in experiment uses the driver's own
procedural scenes. It treats six 6-frame shots as independently exported MP4s.
Both arms render changed shots with the same binary and copy-mux a new silent
320×180 movie. Full rebuild renders all six. Reuse checks the original file
digest before retaining a shot at its original position. The fixed scene names
are valid identities only within this process and these frozen settings.

Five alternating pairs per revision include child startup, lookup, encoding
and final mux in process wall. Seed cost and retained storage are separate.
Peak KiB is the largest child RSS, excluding Python. Outside the timer, check
the sample clock, sync grid, edit footprint, independent shot decodes and every
decoded picture against the fresh rebuild. Exit nonzero on any mismatch or
either local median below 1.2×. The global replacement is a no-hit control.
Compare only against the same segmented rebuild.
Encoder restarts, short clips and process overhead
can inflate savings relative to a continuous export. This does not measure
the app's disk-cache eligibility, a persistent key, or in-movie replay.

### Cold CPU frame concurrency

On Linux, run `python3 -B bench/export-pair/frame_parallel.py samples.jsonl --collect /path/to/stock`
from the repository root. Omit `--collect` to replay the receipts. Requires
util-linux prlimit, ffmpeg and ffprobe. Use a driver supporting
`EFFECTCRAFT_CPU_INFLIGHT`. The screen requests one frame, two frames and
the unset default in reversed blocks with four Rayon workers. These are
caps, not measurements of simultaneous work. A frame can still use all
workers. Each fresh raw MOV export has a 768 MiB address-space limit.
A peak above 384 MiB RSS stops collection. Neither limit applies to the
post-run decoder or changes application defaults.

Eight frames at 320×180 keep the screen bounded. The three matte scenes
and hidden blur are static controls in this window. Use the delivery suite
for matte transitions and compressed exports. Ordered native frame hashes,
stream descriptions and sizes must match across all six runs of a scene.
Ratios are paired within blocks, then median per scene and across scenes.
A ratio above one for time favours two frames. Render is the driver's
elapsed render stage including in-batch work. Stages may overlap, so
render/job is diagnostic and cannot be added to encode/job. Process time
includes startup through exit and excludes validation. Reject two frames
below 1.15× median render against either control or above 5% peak RSS
growth in any scene versus default. A passing screen warrants a controlled
retest at production sizes, never an automatic change to scheduling.
### Whole-track AAC revision screen (H67)

Run `python3 -B bench/export-pair/audio_revision.py` on Linux with FFmpeg
(libx264 and AAC) and ffprobe. The integration test in
`test_audio_revision.py` uses the same tools. Each private run generates
two independent video clips and one stereo mix. Swap the clips, keeping
the sound continuous. Compare five alternating pairs of fresh AAC vs
copying the entire prior audio track after hashing the WAV and prior MP4.
Both arms copy video and mux once. A changed mix or damaged prior forces
one continuous fresh encode. Never concatenate AAC.

JSONL times include input validation for reuse, process startup, reads,
mux and exit. They exclude source generation, the separately reported
seed delivery and offline output checks. Require identical entire MP4s
within each pair and check the first pair's clocks and decode. The saved
fraction includes the cost of reading the old MP4. The residual includes
startup and I/O, so it cannot isolate mux CPU. This fixed-contract screen
measures iterative cuts only. It neither exercises the native exporter
nor licenses reuse across settings, offsets or mutable user files.

### Closed GOP scheduling

Run `python3 gop_shards.py /path/to/export-pair fresh.jsonl` with a driver
built from this revision. The moving HEVC quality case requests two Rayon
threads for 60 + 13 frames. Add `--control` with another log for serial
bitrate mode. The scene reverses direction before the GOP boundary.
A frozen 13-frame tail fails even if all arms agree. Each run clears inherited
EffectCraft variables and tests unset, zero and one for
`EFFECTCRAFT_GOP_SHARDS` in both orders. Each export must report one
fresh scheduler opening. Quality requires two lanes and shards only
for flag value `1`. Bitrate requires one lane without shards in all three
arms. Both require a zero-based 30 fps timeline with sync samples at
frames 0 and 60 only.
Compare process_s, wall_s and max_rss_kib only after all six rows pass
stream, ordered decoded frame and file hash equality. The debug receipt
confirms admission only. Timing includes logging and cannot establish
simultaneous lane use or the UHD RAM budget.

### Cold one-frame startup screen

Run `python3 startup.py /path/to/export-pair --pairs 5 > startup.jsonl`
on a quiet host with FFmpeg, ffprobe and libx265. Use `--native-only` for
just the built-in HEVC control. Each native wall clock ends at process exit
with a complete one-frame movie. This includes flush and close. It bounds
time to first encoded frame from above and excludes application startup.

The separate external experiment starts a one-picture FFmpeg trial
before or alongside a one-frame raw export, alternating order each pair.
This matches the trial length for a single-picture FFmpeg x265 job in
`host::hardware::software`. Use `--trial-frames 3` as a longer stress control.
`ready_s` ends when both have exited successfully. Only then does a new
FFmpeg process encode the raw MOV. `wall_s` includes this delivery.
`spawn_s` measures Popen return, including scheduling, and is part of
`process_s`. Overlapping stage times cannot be added. Compare paired
reductions within a scene. Reject incomplete runs, changed movie bytes
within either path, and any failure to decode exactly one picture.

This is a scheduling proxy. The synthetic trial only checks FFmpeg exit,
without the installed adapter's binary verification or packet admission.
The native control has no external trial. Its output and codec settings
need not match the proxy. Neither path measures sustained movie throughput.

### Mac process counters

On the Mac, use Python 3.11+, ffmpeg and ffprobe on PATH. Build the same
export-pair caller in both trees with the archive steps above. Use v0.27.1
as BASE and the pinned fork revision as HEAD. From bench/export-pair with
OUT still set to the absolute build directory, run on AC power with other
workloads stopped. The build loop names the candidate stock.

```sh
(
set -e
TMPDIR="$(mktemp -d "$PWD/mac.XXXXXXXX")"
export TMPDIR
test -d "$TMPDIR"
echo "Keep receipts in $TMPDIR"
sw_vers > "$TMPDIR/host.txt"
sysctl hw.model hw.memsize >> "$TMPDIR/host.txt"
shasum -a 256 "$OUT/base" "$OUT/stock" >> "$TMPDIR/host.txt"
python3 run.py --mac-counters --cpu --repeat 5 "$TMPDIR/mac.jsonl" "$OUT/base" "$OUT/stock"
python3 compare.py --mac-counters --repeat 5 "$TMPDIR/mac.jsonl" base stock > "$TMPDIR/comparison.txt"
cat "$TMPDIR/comparison.txt"
)
```

Return the directory with both source SHAs and any build repairs. A failed
command, changed frame or missing counter blocks a speed claim. Inspect
PIXEL_MATCH separately for file differences. Report whole export wall time,
process time, output bytes and peak memory together.

The opt-in field mac_usage records wait4 CPU seconds, peak bytes, page faults
and context switches for the export process. Zero event counts are allowed.
These counters cannot establish host idleness or hardware encoder use.
Comparison requires consistent CPU and RSS totals across each receipt and
withholds scores for incomplete pairs. Pass the flag during comparison to
detect a completely absent counter set. Regenerate old Darwin receipts before
comparison because earlier max_rss_kib values were in bytes on Darwin.

### Stock default audit and device screen

From a clean fork checkout with Git history through `90003cf56d`, run
`python3 -B bench/export-pair/stock_proof.py`. The static inventory covers
31 reviewed trials including #268 (`EFFECTCRAFT_GOP_RAM`, native only,
exactly `1` to opt in). #224 and #236 share a switch, leaving 30 distinct
controls across 27 environment switches, two derived booleans and one
excluded feature. The check compares production guard lines at HEAD to
the reviewed commit and checks the overlap parser, derived host defaults
and Cargo feature separately. A changed guard needs review. This static
check cannot detect every downstream bypass or establish runtime use.
`unreviewed_switches` lists the variables production code gained since
v0.27.1 that no reviewed trial covers. Some of them are on by default.
For a real project through the shipped CLI, use [release_pair.md](release_pair.md).

For a Mac or Linux AnayPC run, use the archive build loop above with
`BASE` extracted from v0.27.1 (`2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd`)
and `HEAD` from the current fork commit. Keep build logs, any repairs and
host details with the results. The manifest records expected revisions
and hashes the supplied binaries. Only the build records establish which
sources produced them. On a quiet machine run once in a new directory.

```sh
python3 -B bench/export-pair/stock_proof.py --run "$OUT" "$OUT/proof"
```

Keep manifest.json, jobs.jsonl and screen.json together. The manifest
labels the guard review as static. The screen reports measured CPU samples
only. The 5× cold target, full GPU and best hardware scenarios remain
modelled pending separate physical validation. Keep jobs.jsonl in the
runner’s original smoke case order, with all jobs for each case together.
Reordered or interleaved blocks invalidate the entire schedule and
withhold all medians. Five alternating
pairs per smoke case include fresh process and whole export clocks,
CPU, peak RSS, size and platform counters. Peak KiB and file bytes must
be positive integers. A file match requires one byte count across all
repetitions of both arms, even if stock is smaller. Invalid CPU, RSS or
size samples and contradictory lengths for a file match withhold all
case medians. Valid regressions retain their measurements and blockers.
Even when both arms
agree, the screen rechecks the recorded stream against the case geometry,
codec, Main10 depth and alpha requirements before reporting medians.
Main10 requires 10-bit 4:2:0 samples (yuv420p10le, yuv420p10be, p010le or
p010be). Matching arms with an unsupported format yield `INVALID_STREAM`
and no medians.
Any missing pair, invalid
counter, changed frame or file, single paired size or RSS increase, or
median paired export or process time ratio above 1 (stock/base) blocks
the screen. Linux swap or over 3% steal also blocks it. Investigate noise
before attributing regressions. A clean SCREEN_ONLY permits further
measurement. It cannot qualify default routing, GPU, hardware codecs or
a speed claim. Native Windows lacks the runner's wait4 counters.
