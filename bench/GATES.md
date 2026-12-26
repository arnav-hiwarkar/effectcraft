# Paired movie checks

This fork benchmark reports timing, peak RSS and decoded equality. Its controls
run on pushes to `10wh/gates`. A passing control run only validates the
verifier. It does not qualify any engine build for promotion.

## Evidence required before measuring

Prepare one immutable JSON plan in a trusted fork CI job. Record the run ID
and attempt as a single string (for example `"123456.1"`). For both `base`
and `head`, record the exact checked-out 40-digit `commit` and the SHA-256
of the resulting `binary`. Keep build logs with the compiler flags and any
patch hashes. Distribute the same plan and binaries to every measuring job.

The `scenes` object must include separate projects under `demo`, `title`,
`cards`, `moving`, `grid`, `footage`, `fractal`, `three`, `mattes`, `mblur`,
`moving4k`, `cards4k`, `alpha`, `deep`, and `odd`. Choose sources before collecting numbers.
Extra cases count once each in the geometric mean. Each project has a distinct
SHA-256. Review scene content, file dependencies and the intended colour
space independently. Hashing a file cannot tell whether it exercises a path.

Each scene has the following shape. Fill the hash fields from trusted inputs
and encoder-side captures. Derive expected properties from the source plan,
never from a movie being checked.

```json
{
  "source": "<sha256 of project>", "source_width": 1920, "source_height": 1080,
  "media": {"clip.mov": "<sha256 of referenced media>"},
  "recon": {"base": "<sha256>", "head": "<sha256>"},
  "comp": "Main", "extension": "mp4", "format": "h264", "options": [],
  "codec_name": "h264", "width": 1920, "height": 1080, "frames": 180,
  "fps": "30000/1001", "pix_fmt": "yuv420p", "sample_aspect_ratio": "1:1",
  "color_primaries": "bt709", "color_transfer": "bt709",
  "color_space": "bt709", "color_range": "tv", "audio": null
}
```

Specify both original and intended output geometry. The `odd` case can
describe a 1919×1079 source and a planned 1918×1078 H.264 crop. Keep a
separate format-compatibility flag for any crop. The `deep` case requires
10-bit output and the `alpha` case requires an alpha-carrying movie.
Use an empty `media` object for self-contained projects. List referenced media
relative to the project. For audio, replace null with an object containing
`codec_name`, `sample_rate` (string), `channels` (integer), `start` (rational
seconds as a string), and `samples` (integer samples per channel). Include
all expected samples after applying priming and trim. A clock that cannot
represent the requested timestamps exactly is unsupported by this verifier.

Reconstruction files are raw, unpadded, native pixel format in presentation
order, including alpha where applicable. Capture them from a separate
untimed run with the same encoder build, settings, and input. Never generate
them by decoding the measured output. A build without an independent
reconstruction capture cannot supply a complete pair.

## Running in fork CI

Use Python 3.11+, GNU time, ffprobe and ffmpeg. In the same workflow run,
dispatch each scene to its own runner with five consecutive repetitions.
Each pair alternates which executable runs first. Use identical settings and
a clean environment. Never load command-line options from external results.

```bash
set -euo pipefail
for rep in 1 2 3 4 5; do
  python3 bench/corpus_gate.py plan.json pair "$scene" "$rep" \
    "$project" cli-base cli-head base.yuv head.yuv > "$scene-$rep.json"
done
```

Collect those files in a dedicated directory. Require every measuring job
to succeed. A missing or invalid row must fail the reporting job.

```bash
python3 bench/corpus_gate.py plan.json summary rows/*.json
```

For each scene the output includes baseline and head medians in nanoseconds
and KiB, ratios (baseline divided by head), and a file-byte change flag. A
speed ratio below one fails the summary after it prints the worst regression.
A ratio of two for memory means half the peak RSS. A per-build change across
runs is rejected. A between-build container change is accepted if the exact
decoded picture, audio and checked plan fields agree. A decoded difference
requires a separate correct-different quality study.

## Limits

The script checks CFR movies with an initial keyframe and at least one
additional seekable keyframe. Images, short clips without a later keyframe,
other stream layouts, ambiguous tags, unsupported decoder alpha handling and
inexact audio clocks must use dedicated checks. This verifies the decoder's
reported colour values. It does not independently parse container and
bitstream colour declarations, measure an HDR or alpha chart, establish
profile/level compliance, test hardware players, calculate matched-quality
BD-rate, exercise interrupted overwrites, or reproduce all G6 stress scenes.
Keep these gates open until the corresponding evidence exists. Scripts
consume trusted local CI artifacts. They do not authenticate externally
supplied logs or inspect how captures were produced.

## Matched-quality diagnostic

Run `python3 bench/rate_gate.py study.json` separately for every scene and
rate mode. Each study is a trusted manifest with `run` (ID and attempt),
`scene`, `mode` (`cq` or `bitrate`), and the movie plan fields from
`codec_name` through `audio` above. Include `reference` (path to native
unpadded, display-order, pre-encode YUV), `reference_sha256` and
`reference_color_range`. The reference must be the same for both builds.
Do not use a decoded movie as the source.

Record `reference_color_range` from the producer of the captured planes,
using `tv` for limited range or `pc` for full range. For example, the
limited-range conversion in `crates/raster/src/yuv.rs` produces `tv`.
Raw planes have no range tag. Do not infer it from sample extrema or
copy it from the movie. Missing or conflicting range evidence blocks
scoring. The verifier requires the movie stream and every decoded frame
to match the planned `color_range`. It attaches the producer's matching
metadata to the raw filter input only, without rescaling either signal.
The raw input queue holds up to 128 frames and 256 MiB of packed data.
Any FFmpeg warning, including queue saturation, still blocks scoring.

Supply a `base` and `head` object, each containing a
`commit` SHA and a `movies` list. Each list entry contains the encoder
`setting`, `path` and `sha256`. Paths are relative to the manifest. Use
at least four distinct settings per build in increasing order of measured
video payload size. The script measures video packet bytes directly and
excludes audio and container overhead.

This tool handles 8-bit and 10-bit planar YUV 4:2:0 only. Both builds must
meet the same metadata, timing and geometry plan. The script computes
per-frame Y, U and V PSNR from ffmpeg's rounded frame statistics and pools
normalized squared errors for each plane. It integrates piecewise-linear
log payload size against pooled PSNR over the shared quality range. Duration
is fixed, so the fractional size difference equals the fractional bitrate
difference. For each frame the tool compares PSNR at the combined rate
knots inside the shared size interval. It reports the largest drop, frame
number, matched size and overlap widths without extrapolation. Flat curves,
infinite scores, no shared interval or invalid inputs block scoring. The
report always marks the remaining quality and corpus checks as open.
