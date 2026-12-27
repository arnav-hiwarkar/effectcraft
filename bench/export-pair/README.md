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

Use Python 3.11 or newer and FFmpeg with ffprobe. The default run alternates order across three repetitions, four Rayon threads, 21 cases. Add `--full` to both commands for 1920×1080 in the first twelve cases. Matte runs span 24 frames to include full coverage and then edge motion. The nine other scenes in this group run four frames by default and twelve with `--full`. Use `--codecs-only` on both for the compressed subset. Keep any patched codec binary separate and verify its actual craft-video compiler-artifact manifest path before including it. Keep the machine free of builds during timing.

The comparison reports median paired job wall ratios and maximum RSS per side. It requires all repeats, stable binary identity, matching geometry and native pixel format, matching decoded hashes for every frame, and motion except in the covered control. Changed compressed outputs require separate quality analysis. The comparison withholds speedups for those cases. One repetition is a screening result only. File equality is stricter than decoded pixel equality. Neither establishes correct presentation timestamps or colour metadata.

The final rows give equal weight to each requested case. For job wall time,
process wall time and peak RSS, divide baseline by candidate inside each pair,
take the median per case, then report the geometric mean and the smallest
ratio with its case. Values above one favour the candidate. The two MiB
columns separately show maximum peaks. A missing or rejected case withholds
all aggregates. Runs below five pairs are screens. Keep compressed-only and
full-corpus summaries separate.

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

For the release gate select the fork's **Export regression gate** on
`10wh/all`, set `base_sha` to the pinned main / 0.27.1 commit
`2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd`, and enable only
`compare_stack`. The `hevc-square` job consumes the same four builds
as the mixed-codec gate. Other baselines and ordinary push runs do
not produce this evidence. A missing job, failed build or incomplete
report supplies no speed claim.

Both patched builds apply the ordered digest-pinned stack in disposable
archives. The builder hashes the staged video manifest and Rust sources,
then references that digest with a compiler optimization barrier in
the staged HEVC constructor. This adds a small, unmeasured operation at
encoder creation. The gate requires the staged HEVC feature, the same
source digest in both patched executables, its absence from both stock
executables and four distinct CLI digests from the same run attempt.
This identifies linked code. It cannot prove a particular hint fired.

One CPU runner generates the 15 HEVC projects with the stock release
before timing. For each scene the runner measures release stock, release
patched, head stock and head patched, then reverses that order. Five
blocks yield 40 fresh processes per scene and 600 timed exports in total.
Every direct contrast projects to five ABBA blocks. Seconds and peak KiB
are per-arm medians. Each wall and RSS ratio is the median of five
left/right block-total ratios. Scene weights are equal. The stock,
application and combined comparisons do not substitute for either
same-revision encoder comparison.

FFmpeg independently checks each distinct movie, including Main10 format,
colour, frame count, timestamps, sync seek and audio. The first sweep
establishes stable file hashes for each arm. Changed decodes trigger
an untimed shared RGB8 PNG render from stock main, cropped at the right
and bottom for odd dimensions and converted to limited BT.709 10-bit
4:2:0. This proxy cannot certify deep-source precision, perceptual parity
or BD-rate. Per-plane squared errors and reference hashes stay in the
scene evidence. The screening budgets follow [HEVC parallel quality
limits](../../docs/tessera/hevc-parallel.md#compare-size-and-independently-decoded-psnr)
using video packet bytes for MP4.

* **KILL** on either same-revision wall geomean below 1.5×, independent
  decode or seek failure, changed PCM, video payload growth above 5%,
  pooled loss above 0.10 dB in any plane, or a frame loss above 0.50 dB
  in any plane. Losing an exact reconstruction also fails.
* **HOLD** on a scene slowdown above 5%, the existing RSS regression
  policy or a failed cross-revision quality comparison. Keep the
  mixed-codec gate and hardware calibration requirements separate.
* **INCOMPLETE** on missing inputs, identity drift, unverified executions
  or partial results. Retain the `hevc-square-<attempt>` artifact with its
  manifest, raw scene records, verdict, summary, CPU and decoder details.

### Single-revision diagnostic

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
