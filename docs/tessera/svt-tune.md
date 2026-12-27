# SVT random-access tuning experiment

Extend H14 on identical limited-range BT.709 I420. Compare mainline VQ at P8
with mainline VMAF and the HDR and PSYEX forks at VQ, first P8 then P10.
The fork name does not make the input HDR. These are byte-changing offline
experiments. No change to the pinned SVT 4.0 CBR provider.

Before data collection, predict at least 5% lower VMAF BD-rate at equal
encode time or 1.2× faster at equal BD. Kill any positive BD-rate on Y, U,
V, mean VMAF or worst 5% VMAF at matched speed, or visible text damage.
Use actual payload, require at least four overlapping ladder points per arm,
hold incomplete or unstable evidence, and keep the separate H14 patched
baseline gate. Compare cold encoder processes, never infer whole-job speed.
Iterative exports, cuts-only reuse, hardware and PNG are negative controls.

[AOMedia releases](https://github.com/AOMediaCodec/SVT-AV1/releases) put
TUNE-VMAF in 4.2 VOD and dynamic preset changes under RTC. Do not combine
them. [Mainline parameters](https://github.com/AOMediaCodec/SVT-AV1/blob/main/Docs/Parameters.md)
assign 5 to VMAF. [PSYEX parameters](https://github.com/BlueSwordM/svt-av1-psyex/blob/master/Docs/Parameters.md)
and the [HDR project](https://github.com/juliobbv-p/svt-av1-hdr)
describe separate perceptual encoders. Test each independently.

## Run one paired screen

Supply trusted, self-contained FFmpeg builds with libsvtav1. The executable
hash alone cannot identify a separately loaded shared library. Use identical
mainline binaries for VMAF and P10 VQ controls. For HDR or PSYEX supply a
distinct head build with the corresponding library banner. Keep the wrapper
revision, compiler and CPU settings matched. No downloads or provider changes.

```sh
python3 bench/export-pair/svt_tune.py --scene title --size 1920 1080 \
  --frames 240 --reference title.i420 --base /opt/main/ffmpeg \
  --head /opt/main/ffmpeg --candidate library-svt10-vmaf \
  --rates 1000 2000 4000 8000 --reducer /opt/tools/main10-bd
```

Use a common scoring host with NumPy, ffprobe and libvmaf-enabled ffmpeg
on PATH. The reference is 30 fps, 8-bit limited-range 4:2:0 BT.709. Use
`library-svt8-hdr`, `library-svt8-psyex` and `library-svt8-vmaf` before
trying the corresponding 10 presets. Run `library-svt10-main` as the
speed-only control. Use the same scene across arms. Repeat on title, cards,
moving, demo, heavy, footage, grain, gradients, saturated edges, rapid cuts,
and UHD. Keep failed scenes in the record.

Five ABBA blocks per target measure fresh process launch through MP4 close.
Scoring runs separately on the first movie after byte stability checks.
The existing main10-bd reducer consumes actual packet bytes, median wall
microseconds and five decoded scores. At each curve's worst speed require
at least parity for the 5% rate route or 1.2× for the speed route.
A positive BD-rate on any curve kills the candidate. Missing evidence,
nonmonotone curves or insufficient gains hold. Review still requires visual
inspection of text, transients and grain, then stock and patched comparisons
with the same recipe in helpers/ffmpeg/encoder_oracle.py. This screen cannot
certify native HDR, 10-bit, low-delay, interactive reuse or end-to-end export.
