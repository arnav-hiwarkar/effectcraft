# Matching video size in the hardware export experiment

**Unmeasured prototype.** The experiment gives the operator a quality control to
sweep on Apple hardware. It does not automatically match a file size. It changes
neither the regular application nor saved render settings.

## Why compare at equal bytes?

In the earlier virtual M1 trial (run 51942919985, app 3c3ffb13c), VT movies
occupied only 14.8–21.0% of the corresponding software file sizes. The decoded
pictures lost quality against a separately rendered, lossy ProRes 4444 XQ proxy.

| Scene | H.264 average PSNR change | HEVC average PSNR change |
| --- | ---: | ---: |
| Title | −4.591 dB | −3.969 dB |
| Moving | −2.023 dB | −1.173 dB |

There was no 4K title reference. Across title, moving and 4K title, geometric
mean speedups from three fixed-order runs per scene were 1.872× and 13.097×
respectively for H.264 and HEVC. The measurements predate the hardware branch
base 46b4f4f5b. Warmup drift and helper memory excluded from RSS limit their use.

The existing helper requests an average bitrate and attempts a one-second peak
limit at 1.5 times that rate. The peak setter can fail without ending the job.
The evidence leaves open both why the encoders spent different amounts and how
much distortion remains at comparable sizes. A quality target might allow more
bits for detailed frames and sharp text. A uniform multiplier derived from the
old file sizes would assume the same response across content and codecs.

## What the archived movies show at equal quality

The movies of that run were scored again later, against a software quality ladder
of the same pictures. Bytes and quality are measured. Speed at equal quality is a
model. VideoToolbox stays off unless an installed calibration admits it.

**The hardware was not short of bits.** It spent 1.8 to 19% of the requested
bitrate on all six movies and settled at one low picture QP, 18 to 20 for HEVC
and 23 or 24 for H.264. Software met the same request by going down to QP 1. A higher
`AverageBitRate` therefore cannot improve these scenes. Sweep low bitrates to get
distinct points, or use the quality control described below.

Bytes the hardware movie used, relative to software bytes at the same PSNR:

| Scene, codec | Built-in encoder, Y / U / V | x264 or x265 medium, Y / U / V |
| --- | ---: | ---: |
| Moving, HEVC | 0.92 / 1.19 / 1.16 | 1.01 / 1.43 / 1.41 |
| Title, HEVC | 1.29 / 1.23 / 1.18 | 2.18 / 1.96 / 1.89 |
| Moving, H.264 | 0.56 / 0.62 / 0.58 | 1.12 / 1.59 / 1.45 |
| Title, H.264 | 0.70 / 0.68 / 0.80 | 1.94 / 1.97 / 2.48 |

- **HEVC fails** a budget of 15% more bytes on both scenes.
- **H.264 passes** it against the built-in encoder, but was only 1.5 to 1.7 times
  as fast before correcting for quality.
- Software saves just 3 to 14% of its encoder time at the hardware's luma quality.
  Scaling the median export times by that gives about 9.4 (moving) and 11.1 (title)
  times for HEVC, and 1.4 and 1.6 times for H.264.

Limits: one virtual M1, two 1080p scenes, one hardware point each, PSNR only, and
no quality result for the 4K title. The reference is the software movie at QP 1,
within 63 to 66 dB of the other codec's, because the exact input planes were not
kept. The ProRes proxy above has an error of its own near 54 dB on the moving
scene, so it understates both encoders. The built-in ladder uses fixed QP and the
unpatched encoder. The optional encoder patches make software HEVC faster, so they
shrink its hardware advantage. None of this can produce an installed table.

[`operating_point.py`](../bench/export-pair/operating_point.py) repeats the check
on one hardware movie. Give it the I420 reference, size, rate, requested kbps, the
movie, and four or more software movies with their encoder time in microseconds:

```sh
python3 bench/export-pair/operating_point.py source.i420 1920x1080 30 15000 vt.mp4 \
  qp26.mp4=40310000 qp22.mp4=41950000 qp18.mp4=43330000 qp14.mp4=45460000
```

It prints `within`, `over`, or `hold` when the quality lies outside the ladder.

## Requesting one point

The headless example accepts an optional final argument after the software
bitrate. For example, these three invocations specify H.264 for the same input.

```text
hardware_export - project.ecproj "Comp 1" software.mp4 h264 15000
hardware_export HELPER project.ecproj "Comp 1" average.mp4 h264 15000
hardware_export HELPER project.ecproj "Comp 1" quality.mp4 h264 15000 --vt-quality-permille=800
```

Use the path of the standalone helper in place of `HELPER`. Repeat separately
with `hevc`. VT receives the integer point (1–1000) divided by 1000.
The example point is illustrative. It has no equivalence to a software quality
scale. In the third invocation 15000 kbps is the software fallback setting only.
There is no simultaneous average or peak bitrate request.

The host passes the point at launch so the helper can probe just that mode per
codec. The VideoToolbox device must advertise `vt_quality_permille` in the same
capability entry that covers profile, depth and dimensions. In this experimental
v1 extension, `encode.open` carries that integer and `bitrate_kbps: 0`. The helper
refuses mixed settings and requires the point to agree with its probe. Ordinary
bitrate messages omit the extension and retain their positive bitrate.

The probe, configuration-picture session and actual encoder must all accept
the `Quality` CFString property, prepare successfully, report hardware use and
read the requested value back within single-precision rounding tolerance.
Unsupported keys, unavailable readback and coarser quantization can therefore
exclude a device. A successful `encode.opened` must echo the exact integer and
report `hardware: true`. The host rejects a missing, changed or unsolicited
point. Look for both the hardware encoder marker and `VT quality 800/1000` in
the render log. A successful export alone can mean software fallback.

The existing pre-frame refusal path logs the reason and uses the original
software codec and bitrate. Cancellation remains cancellation. Failures after
submission abort the movie. H.264 High and HEVC Main remain distinct, with the
same limited Rec. 709 8-bit 4:2:0 planes, closed GOPs and no frame reordering.
The usual configuration and packet validation stays in force.

## Future decision procedure

1. Use identical inputs, settings, frame counts, audio and timestamps. Verify
   the hashes of the exact pre-encode YUV planes. Keep the original VT bitrate
   encode as a control and the software encode as the size and quality reference.
2. For each scene and codec, sum the video sample lengths. Sweep several quality
   points, bracket the software byte count and refine between observed points.
   Retain the closest match by bytes before inspecting quality. Report video bytes,
   whole-file bytes, point, calibration cost and any nonmonotonic response. Reject
   comparisons outside ±5% of software video bytes or with fallback. Also compare
   the legacy VT rate curve at matched bytes where possible.
3. Decode every frame against the original planes. Report per-plane and combined
   PSNR, worst frames, visible edge damage, timing, seek and colour checks.
   Reject any decode, metadata, frame, hardware or settings mismatch. Stop
   promotion for visible damage or an average PSNR loss above 0.5 dB on any
   matched scene versus software.
4. Alternate at least five timed pairs at the fixed points, recording end-to-end
   wall time and combined app and helper memory. Require a lower median wall time
   than software for each codec. Keep search cost separate and include it in any
   claim about automatic matching. There is no such claim for this prototype.

## Re-score saved CPU and VideoToolbox movies with VMAF v1

The standalone `software-bd --vt-v1` command reads completed movies. Use it
outside export timing. It never launches an encoder, enables a provider or
changes the [five-metric BD gate](tessera/software-bd.md). Exit 0 applies
only to the supplied pairs. Exit 1 holds incomplete or unmatched evidence.
It is possible to score one pair without a bitrate ladder.

Supply trusted local FFprobe and FFmpeg on PATH and a directory containing
the official [SDR v1.0.16 models](https://github.com/Netflix/vmaf/blob/master/resource/doc/models_v1.md).
The tool requests `vmaf_v1.0.16_3d0h.json` at 1920×1080 and
`vmaf_v1.0.16_1d5h_2160.json` at 3840×2160. Both use a 0–100 scale.
Each row uses one private copy of the selected model under TMPDIR.
Keep the reference and movies immutable throughout the run. The reference
is headerless, tightly packed 8-bit I420 in presentation order with
limited-range BT.709 color. A missing tool, model or requested CSV column
holds the run. No automatic model download or substitution occurs.

### Choosing how to score a movie

The default writes one decoded movie at a time under TMPDIR and scores
it with the [libvmaf CLI](https://github.com/Netflix/vmaf/blob/master/libvmaf/tools/README.md).
This needs 1.5 bytes per pixel per frame in temporary disk space.

Use `--filter` to feed the native decode straight to FFmpeg's
[libvmaf filter](https://ffmpeg.org/ffmpeg-filters.html#libvmaf). This path
requires an FFmpeg build with v1 model support. It avoids both the
temporary I420 movie and the separate metric process. For 180 frames at
3840×2160 that removes a 2,239,488,000-byte file per route. The independent
FFprobe pass still decodes every picture to check presentation timestamps,
duration, format, color and video sample bytes. The scoring graph uses the
declared rational frame rate for the reference. It disables automatic
format conversion and last-frame extension and requires the full sequence
of named frame scores. A failed filter holds the comparison.

Use `--parity` to run both paths on every supplied movie. Any frame score
difference at CSV precision holds the row, even with identical pooled
statistics. Matching paths alone cannot qualify a proxy or a provider.
The two flags work for `retro`, `93` and `95`. For example, with the
variables and TSV described below, run

```sh
software-bd --vt-v1 --parity "$MODELS" "$APP_HEAD" "$MANIFEST" retro < pairs.tsv
software-bd --vt-v1 --filter "$MODELS" "$APP_HEAD" "$MANIFEST" retro < pairs.tsv
```

For timing, alternate default and filter runs on the same files. Record
the tool builds and model hashes. Each movie reports `probe_us`,
`decode_score_us`, `raw_file_bytes` and `total_us`. The total covers the
probe and scoring paths for that movie. It excludes row setup, model
copying, and the original export. Parity runs always score the staged
path first and include both paths in the total. Use them for correctness
only. No speedup has been measured.

### Historical comparison

The [earlier run](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51942919985)
used 30 fps. The summary commits contain timing and PSNR reports. Scoring
requires the actual paired movies and aligned reference pictures. Where
only the old ProRes proxy survives, convert it once to the reference format
using its recorded matrix and range. Mark it `proxy` even after conversion.
For the 180-frame UHD title, record missing evidence unless its own UHD
reference is available. Neither a resized 1080p proxy nor the CPU movie
itself is an original reference.

With the helper binary on PATH, run from the directory of the saved files.
Set APP_HEAD to the full application commit, MANIFEST to the experiment
SHA-256, MOVING_CASE to the case SHA-256 and MODELS to the model directory.

```sh
printf 'retro\tmoving\thevc\t%s\t30/1\t60\tproxy\tmoving-proxy.yuv\tmoving-builtin-hevc.mp4\t-\t-\tverified-vt\taverage\t-\tmoving-vt-hevc.mp4\n' \
  "$MOVING_CASE" | software-bd --vt-v1 "$MODELS" "$APP_HEAD" "$MANIFEST" retro
```

This example prints diagnostic scores and **HOLD**. Repeat with the title
pair (180 frames) and with each codec separately. For new evidence,
`original` requires the actual shared pre-encode I420 frames. Each row
uses tab-separated fields, no header, in the following order.

```text
stage scene codec case_sha256 fps frames original|proxy reference.yuv cpu.mp4 cpu_us search_us verified-vt recipe vt_us vt.mp4
```

* Use lowercase full hex digests. Bind the tool and model hashes, build,
  scene timeline, sample selection, reference hashes, codec settings,
  hardware readback, input and output identities and timings in the
  manifest. The tool checks syntax and pairing. The producer attests to
  these facts and must supply `verified-vt` only after checking the actual
  hardware session and absence of fallback. Label a fallback differently
  to make it hold. Retain failed trials.
* Use `h264` or `hevc`. Use `24/1`, `25/1`, `30/1`, `24000/1001` or
  `30000/1001`. Movies must contain a single native video track, one
  compressed video sample per picture, constant cadence starting at zero
  and unrotated progressive 4:2:0 SDR pictures. Verify rotation, scan and
  reference alignment separately. FFprobe supplies decoded frame metadata
  and packet sizes in presentation order. FFmpeg decodes at native size
  without frame duplication. The scorer checks every frame index.
* Report `demo`, `title`, `cards`, `moving`, `footage`, `heavy` and `short`
  at 1080p. Use `title4k`, `cards4k`, `moving4k` and `footage4k` at UHD.
  Keep alpha, 10-bit, odd geometry, HDR and high frame rates as separate
  controls. They cannot qualify here. Missing scenes have no verdict.
* The mean of the lowest **ceil(frame count / 20)** scores includes at
  least one frame. The tool reports those zero-based indices and scores
  per route, the difference between tail means and the mean of the worst
  aligned VT-minus-CPU frame differences. Inspect the latter indices for
  moving damage even if both independently sorted tails look similar.
* A retrospective row uses `retro` and dashes for timings. A quality screen
  requires original evidence, VT sample bytes within ±5% of CPU and no
  drop in either mean or worst-5% mean. Check chroma PSNR, text edges,
  seek, audio and paired wall times separately before promotion.

### Search a supplied sample ladder

Use mode `93` or `95` in place of `retro`. Choose the challenging interval
before scoring. Export it with the CPU baseline and at least two distinct
VT settings using the hardware example above. Use stage `sample`, dashes
for cpu_us and search_us, and repeat the last three fields once per VT
setting. Supply a unique recipe name, positive integer elapsed microseconds
and the movie path for each serial trial. The fastest eligible point wins
(ties keep input order). Both mean and worst-5% mean must also meet the
chosen target. A sample row alone prints the choice and holds.

Export the full movie at that setting. Feed the sample row followed by
a `full` row with the same scene, codec, case, fps and winning recipe,
more frames, a full reference, a CPU movie and just one VT movie. Use
measured full CPU and VT whole-export times in microseconds. Supply the
entire search cost in search_us including preparation, trial encoding,
decoding, scoring and selection. Retain the timing evidence separately.
Confirmation holds on a mean or tail prediction error above 1.5 points,
no wall saving, search time shorter than the serial VT trials, or search
cost over 15% of the gross saving. The reported ratio charges search time.
This is an offline experiment. It cannot validate timing attestations,
establish a corpus-wide speedup or qualify a default.
