# Explicit AMF and QSV rate trials

These are opt-in requests for the Linux and Windows process provider.
Hardware acceptance, speed, quality and energy use remain unmeasured.
Use a trusted installation as described in the
[provider setup](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md).
The host pins the API separately for each child. On Linux, QSV still
requires an Intel render node. No binary or driver is bundled.

| Selector before the equals sign | Requested control | Eligible output |
| --- | --- | --- |
| `amf-speed-vbr`, `amf-balanced-vbr`, `amf-quality-vbr` | AMF quality preset with peak VBR | H.264 High or HEVC Main/Main10 at explicit bitrate |
| Same AMF prefixes ending in `-cqp` | Equal I and P QP, zero bitrate | HEVC Main/Main10 at project quality, key interval ≥ 2 |
| `qsv-lp7-vbr`, `qsv-std7-vbr` | Low power on/off, target usage 7, async depth 4, peak above target | Same as AMF VBR |
| `qsv-lp7-cqp`, `qsv-std7-cqp` | Same power, usage and queue controls, quantizer scale with zero bitrate | Same as AMF CQP |

Replace 7 with any integer from 1 through 7. The original unsuffixed
QSV power trials keep depth one and their bitrate policy. AMF keeps
low-latency usage in every arm. Neither its usage nor its speed preset
certifies reduced power. See the [AMD option tables](https://github.com/GPUOpen-LibrariesAndSDKs/AMF/wiki/AMF-Encoder-Settings-and-Tuning-in-FFmpeg)
and [FFmpeg QSV controls](https://ffmpeg.org/ffmpeg-codecs.html#QSV-Encoders).

Example render arguments, one trial per comparison run

```text
--format hevc --profile main10 --rate-control quality --video-quality 70 --video-helper qsv-lp7-cqp=/absolute/path/to/hwencode-provider
--format hevc --profile main --rate-control bitrate --bitrate 12000 --video-helper amf-balanced-vbr=/absolute/path/to/hwencode-provider
```

Leave `EFFECTCRAFT_HW_RATE` and `EFFECTCRAFT_HW_BFRAMES` unset.
Explicit VBR is compatible only with the VBR rows. CBR and reordered
pictures conflict with every row. VBR uses twice the target as the peak
and one second of peak buffering. The 5% video size guard still applies
to both modes, using the existing estimate for quality jobs. A miss
aborts publication, including undershoot on static material.

The host passes only the validated suffix as `--encode-mode=lp7-cqp`
or its counterpart. The provider filters the advertised profiles and
controls, then checks the same row again before starting an encoder.
The optional `requested_mode` field on `encode.opened` must match that
suffix. The host checks the provider, profile, depth, rate request,
geometry, cadence, key interval, zero reorder and three checked probe
packets plus delay. CQP also requires the existing [slice checks](astra20-cqp-roi.md)
on both probe and movie. A receipt records requested switches. It cannot
confirm the driver, clock, effective preset or physical execution.
Pre-input refusal permits fallback. A movie failure after input is terminal.

## Falsification plan

Compare `qsv-lp7` against `qsv-lp7-vbr` with identical VBR to isolate
queue depth. Compare lp and std at the same depth and level to test
power selection. Sweep the three AMF presets with fixed usage. Keep
the software export and plain provider as separate controls. A tenfold
whole-job gain requires more than 90% of baseline wall time to be
removable. Routing a former software fallback to a media engine is a
candidate. Changing the queue alone cannot remove rendering time.

| Regime | What would disprove a win |
| --- | --- |
| Short demo | Startup, upload and preroll outweigh any savings |
| Static titles and cut cards | Budget undershoot or ringing at text edges |
| Moving graphics | Missed IDR, broken seeking or degraded transitions |
| Footage and grain | Bitrate overshoot or worse worst-frame quality at comparable bytes |
| Heavy compositions | Rendering dominates end-to-end timing |
| Sustained 4K | Surface pressure, packet limits or delayed output erase the gain |
| Main10 | P010 truncation, incorrect colour or QP drift |
| Alpha and odd input | Acceptance of non-RGB output or odd dimensions at the bridge boundary |

Measure from invocation through publication with matched audio and warm
and cold runs. Count refusals, fallback, failed drains and size misses
separately. Decode every successful movie independently, check timing,
seeks, colour, depth and luma/chroma quality at overlapping byte counts.
Reject promotion on correctness loss, worst-regime regression, or no
repeatable whole-job advantage. Measure joules per completed job before
making any energy claim.

## Optional single-input preroll

Insert `clone-` immediately before the preset, for example
`--video-helper qsv-clone-lp7-cqp=/absolute/path/to/hwencode-provider`
or `amf-clone-speed-vbr` with the same path. Keep the original selector
as the paired control. Only the AMF and QSV rows above qualify.

The helper writes one black NV12 or P010 picture. The installed
[FFmpeg tpad filter](https://ffmpeg.org/ffmpeg-filters.html#tpad)
adds ten copies at the start, before [QSV upload](https://ffmpeg.org/ffmpeg-filters.html#hwupload).
The encoder still gets eleven preroll pictures. The first write permits
only that prefix of output. Subsequent writes permit one picture each.
No motion probe, reordered session or other provider uses this filter.

The exact requested mode and `probe_inputs: 1` must come back at open.
`probe_frames` counts the expanded prefix. Three packets including two
IDRs are checked before movie submission. The remaining eight are checked
and discarded as the pipeline drains. The movie still starts on its own
IDR, with timestamp zero after removing the whole prefix. A missing
filter, blocked preroll or inconsistent receipt can cause pre-input
refusal. A bad movie boundary, missing packet or extra tail fails the job.

| Tight input | Eleven direct writes | One write | Bytes avoided per open |
| --- | ---: | ---: | ---: |
| 1920×1080 NV12 | 34,214,400 | 3,110,400 | 31,104,000 |
| 3840×2160 NV12 | 136,857,600 | 12,441,600 | 124,416,000 |
| 3840×2160 P010 | 273,715,200 | 24,883,200 | 248,832,000 |

These are calculated payload sizes for the helper-to-encoder pipe.
With N movie pictures its total byte ratio is (N + 11) / (N + 1).
Even a one-picture movie therefore reaches only 6× on this link.
The filter still feeds all device uploads and all encoder work.
Reject an end-to-end 10× prediction from this change alone.

A standalone FFmpeg 9.1 rawvideo pipe experiment at 128×128 compared
the direct and cloned prefixes at 24, 30000/1001, 60000/1001 and 240 fps
in both layouts. With stdin held open, all eleven framecrc rows arrived
before any movie data. Three distinct movie inputs followed. All
timestamps, durations and packet checksums matched across the two paths.
This covers filter semantics only. Driver latency, encoder output,
quality and whole-job speed remain unmeasured. Recheck on each target
installation, including whether output appears before another input is
needed, and include refused attempts in short-job timings.
