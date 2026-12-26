# Sampled delivery quality experiment

The native `effectcraft-export` example `target_quality` supports paired analysis and two tuning modes.
`compare` measures already decoded CPU and VideoToolbox pictures.
`tune` searches installed SVT-AV1 settings, encodes one silent MP4 with
the selected setting, and evaluates every output picture before publication.
The example operates on rendered planar inputs outside the render queue.
It changes no default and makes no visual or speed guarantee.

## Inputs

Use a trusted Unix lab environment with an operator-supplied `vmaf`
executable, the authentic SDR [v1.0.16 model directory](https://github.com/Netflix/vmaf/blob/master/resource/doc/models_v1.md),
and, for tuning, `ffmpeg` with the [libsvtav1 encoder](https://ffmpeg.org/ffmpeg-codecs.html#libsvtav1)
and an AV1 decoder. No programs or models are downloaded. Use paths without
colons or equals signs for the model directory. Record binary versions,
effective controls and model digests separately. The example names the
model explicitly and requires the [CLI](https://github.com/Netflix/vmaf/blob/master/libvmaf/tools/README.md)
to report its named score for each successive index. Failure ends the run.

Supply native 1920×1080 (3H model) or 3840×2160 (1.5H model), progressive
24, 25 or 30 fps SDR BT.709 limited range. Each `.yuv` file contains
tightly packed Y, Cb and Cr planes in presentation order, 4:2:0 at 8 bits
or low-aligned little-endian 10 bits. Use the same depth throughout.
The instrument checks lengths and 10-bit sample bounds. Raw files cannot
attest their own color, frame order, depth, source identity or timing.
Preserve immutable inputs, verify the independent decoder and align all
frames before running. Exclude HDR, alpha, odd dimensions, HFR, other
display sizes, scaled output and mixed-depth comparisons.

Shot ends are increasing exclusive frame indices starting from an implicit
zero. Include the total count. Supply up to 128 shots and 1,000,000 frames.
The example below uses three shots, a mean floor of 95 and a lowest-5%
mean floor of 93. Both are experimental. `BASELINE_US` must come from a
matched, independently timed, quality-qualified full encode on the same
machine, including process startup, input reads, mux and drain. Exclude
render time. Do not substitute isolated hardware throughput.

```sh
target_quality compare "$MODEL_DIR" 1920 1080 8 25 500,900,1500 95 93 reference.yuv cpu.yuv vt.yuv
target_quality tune "$MODEL_DIR" 1920 1080 8 25 500,900,1500 95 93 reference.yuv "$BASELINE_US" new.mp4
```

The comparison reports both absolute values and VT minus CPU differences.
Success means the measurements completed. Inspect `meets_floors` for each
movie, account for payload size, and check text, edges and banding before
drawing conclusions. A threshold alone cannot demonstrate equivalence.

## Search and rejection

1. Probe up to five evenly spaced windows per shot, each at most 12 frames.
   Rank by spatial and temporal differences on four rows per plane. Copy
   the most active contiguous window from each shot and try harder windows
   first. A thin mark between sampled rows or a quiet gradient can escape.
2. Time separate encodes at presets 10, 8 and 6, at CRF 24 and 36. Decode
   each sample and score all frames. A failing shot vetoes its recipe.
   For a crossing, measure one interior CRF chosen by linear interpolation
   of the smaller quality margin. Use the midpoint if early rejection left
   the margin unknown. No estimate can win. This bounded search can miss
   better settings, especially on nonmonotone curves.
3. Rank complete passing recipes by total sample encode time, breaking
   ties by smaller sample file bytes. This weights similar-length windows
   equally and includes startup per shot. Short trials force key starts,
   may distort relative speed, and give no guarantee about long GOPs.
4. Encode the full reference continuously once. Decode every frame.
   Report mean, nearest-rank fifth percentile and mean of the lowest
   `ceil(N/20)` scores for the movie and each shot. At 12 frames the
   tail floor tests the minimum. Reject a floor miss or a sample-to-full
   mean discrepancy above 1.5 points on any shot.
5. Search includes validation, sample selection, failed trials, process
   startup, decoding and metrics. Reject if it exceeds 15% of baseline
   minus selected full encode time, or if time through full verification
   reaches baseline. Stop between probes when even a zero-cost full encode
   cannot pass. Timing is one observation, with no confidence interval.
   A successful gate links the staged file to an unused destination on
   the same filesystem. Hard-link failure ends the run without replacement.

Use a private staging parent with room for every sample window, the movie,
metric logs and, in regular file mode, one raw decoded movie. The tools are blocking subprocesses.
Apply lab time and disk limits externally. The example does not validate
MP4 seek behavior, timestamps, player compatibility or audio. Review those
independently before using a delivery. Retain unsuccessful attempts when
reporting paired results and repeat alternating runs before claiming gains.

## Streaming decoded pictures on Unix

Replace `tune` with `tune-stream` to pass decoded raw video to the metric
through a 64 KiB buffer in every trial, including full verification.
This needs a working `/dev/stdin` and a scorer that accepts non-seekable
raw input. The staging directory contains a private `.yuv` symlink to the
scorer’s own stdin. Reference windows and the encoded movie still use files.
If the installed tool cannot consume a pipe, the attempt fails. Run `tune`
separately for the file-backed path.

The relay reads exactly the planned byte count, checks 10-bit words even
when split across reads, and requires EOF. Both processes must exit
successfully. The same complete ordered CSV and shot gates apply. Keep
external time limits on the entire process group. Compare all frame scores
for matched recipes and identical input files before treating the modes as
interchangeable. Different measured times may change the selected recipe.
The stream saves decoded staging space but can increase CPU contention.
