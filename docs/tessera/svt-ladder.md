# SVT-AV1 recipe ladder at equal size

`bench/export-pair/svt_ladder.py` ranks presets, tunes, tiles and parallelism
for the opt-in SVT helper. Every arm gets its own CRF curve on every scene and
is compared with `offline`, the request `svt-av1-offline` makes today. `live`
is the request `svt-av1` makes, given the bitrate the offline encode spent.
Comparing presets at one CRF is not valid, since each spends different bytes.

The kill rule was fixed before measuring: any scene over 5% larger at equal
luma PSNR, or over 15% larger on a chroma plane, kills the arm. Review needs a
5% mean saving, or 1.2× less CPU at no more than 1% extra size. Too little
common quality range on any scene holds the arm.

Use Python 3 with NumPy on a POSIX host and FFmpeg with libsvtav1,
drawtext and an AV1 decoder. To reproduce the four candidates below, run

```sh
cd bench/export-pair
python3 -m unittest test_svt_ladder
python3 svt_ladder.py --arms p10-full p8-full p12 p10-vq --frames 40 > ladder.json
```

For independent runs use disjoint `--scenes` lists and combine their JSON
with `python3 svt_ladder.py --merge a.json b.json`. Merging checks the reported
SVT build and settings. Use the same FFmpeg and fonts for all shards. Wall time from
concurrent shards is not a result. Use one process and `--repeat` for that.

## Measured screen

Eight saved scene reports from SVT 1.7.0 cover CRF 24, 34, 44 and 54, one
encode per point. Each percentage estimates the change in AV1 payload bytes
at equal PSNR by interpolating log bytes over the shared quality range.
The mean is geometric across scenes. CPU ratios compare FFmpeg process CPU
at paired CRF settings, including startup. Higher is faster.

| Candidate | Mean Y size | Worst Y scene | Worst chroma | CPU ratio |
|---|---:|---:|---:|---:|
| p10-full | +3.7% | grain +60.4% | grain U +245.3% | 0.97× |
| p8-full | −20.4% | fractal −6.6% | grain U +161.2% | 0.60× |
| p12 | +22.5% | grain +47.7% | grain U +699.4% | 1.67× |
| p10-vq | +16.7% | grain +202.6% | grain V +2742.7% | 0.97× |

All four fail. At equal size, p8-full gained an estimated 0.14 to 9.01 dB
luma PSNR across the eight scenes. Its grain chroma result vetoed that gain.
Large ratios on nearly flat chroma curves need visual follow-up.

These saved reports predate the strict packet order check. New runs require
consecutive IVF timestamps starting at zero and the expected decoded picture
count on every repeat. They compare decoded planes by position. These checks
cannot prove content identity for a lossy stream with valid timestamps.


A fresh run with strict checks covered bars and grain at the same four rates
(`--scenes bars grain --arms p8-full p10-tiles-lp4 --frames 40`). All 24
encodes decoded with the expected count and packet order. It reproduced
p8-full’s grain U penalty (−0.94 dB at equal size). The tiled candidate also
failed on grain V (+16.2% at equal quality, −0.33 dB at equal size).

## Limits

* PSNR on synthetic scenes at 640×360, 40 frames. No VMAF filter, real footage,
  4K, 10-bit or alpha here, and no visual review of text.
* FFmpeg's SVT 1.7.0, not the 4.0.0 the shared helper pins. `lp` counted
  processors then and is a level now, so parallelism must be measured again.
* Encoder process only. Nothing here is a whole-export time.
* SVT-AV1 is BSD-3-Clause-Clear with the AOMedia Patent License 1.0. Nothing is
  bundled or linked. The operator supplies the program and settles its terms.
