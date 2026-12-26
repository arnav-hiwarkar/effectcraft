# Paired low-power bitrate trials

These native CLI trials can change video bytes. Ordinary `qsv` and
`vaapi` keep their previous encoder arguments. No project can enable a trial.
Follow the [provider setup](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md)
with an operator-supplied hardware encoder. This Linux example assumes a
verified Intel render node and an installed provider.

```sh
export EFFECTCRAFT_HW_PROVIDER=qsv
export EFFECTCRAFT_HW_RENDER_NODE=/dev/dri/renderD128
export EFFECTCRAFT_HW_FFMPEG=/usr/bin/ffmpeg
export EFFECTCRAFT_HW_BFRAMES=0
export EFFECTCRAFT_HW_RATE=vbr
for point in std4 lp4; do
    effectcraft-cli render shot.ecproj --comp Main --out "$point.mp4" \
        --format hevc --profile main10 --rate-control bitrate --bitrate 15000 \
        --keyint 60 --video-helper "qsv-$point=/opt/video/hwencode-provider" --json
done
```

Use `vaapi` in both places for the Linux VAAPI trial. Windows supports QSV
through the [Windows bridge](full-windows.md). Test levels 1 through 7
independently. Start at 4, bracket with 1 and 7, then fill intermediate levels
where the measured tradeoff changes. A higher level requests more speed.
Pair each `lpN` with `stdN` on the same API and installation. Also compare
the unmodified default before adopting a setting.

| Suffix | Low power requested | QSV | Intel VAAPI |
| --- | --- | --- | --- |
| `-stdN` | off | numeric preset N | compression level N |
| `-lpN` | on | numeric preset N | compression level N |

Levels across APIs need separate measurements. The [VPL target usage reference](https://intel.github.io/libvpl/latest/API_ref/VPL_enums.html#targetusage)
allows rounding. VAAPI levels depend on the driver. The [Intel media driver](https://github.com/intel/media-driver#known-issues-and-limitations)
documents HuC requirements for bitrate control and unified entry points on
newer devices. Both runs may use the same physical encoder. The bridge has
no driver readback. An identical result cannot establish a switch to VDEnc.

## Checks during export

The helper receives one additional argument such as `--intel-tune=lp4`.
It sends the requested label in `encode.opened.requested_intel` after the
live IDR probe. The host checks the label, API, rate, profile, depth and zero
reordering before submitting movie frames. It retains the existing final
5% target video byte guard. A failed open can select a fallback. A later
failure aborts publication. Inspect `timing.encoder` for the selected API,
power request and level. Discard fallback runs. These settings require
bitrate mode, zero B-frames and opaque even-sized 4:2:0 Rec. 709. Preserve
the usual AVC High, HEVC Main and Main10 restrictions. The ordinary AMD
VAAPI path remains available without these trial suffixes.

## Offline rejection check

Use the exact pre-encode YUV planes and two independently decoded movies
in presentation order, tight planar Y/U/V 4:2:0, either 8-bit or low-aligned
10-bit little-endian. Do not feed interleaved NV12 or high-aligned P010.
Count only movie video sample bytes after drain, excluding audio, container
and preroll. Supply those two sums in baseline, candidate order.

```sh
cargo run --manifest-path helpers/craft-hwencode/Cargo.toml --example intel_compare -- \
    1920 1080 10 300 "$base_video_bytes" "$trial_video_bytes" source.yuv std4.yuv lp4.yuv
```

The tool streams all three files. It rejects payload differences above 1%
of baseline, truncated or extra data, and invalid 10-bit samples. It rejects
a PSNR loss above 1 dB on any corresponding frame and plane or 0.25 dB
pooled on any plane. A lossless baseline requires exact reconstruction on
that plane. For unmatched bytes, repeat the bitrate sweep to find a pair.
The tool trusts the supplied byte counts and alignment. Check timestamps,
colour, seeks, audio, independent decode and visible defects separately.
Do not accept a point on the basis of the in-export size guard alone.

Measure at least five alternating fresh-process pairs per scene through
publication with no disk cache. Keep the same build, driver, rate mode,
input, frame rate, key interval and depth. Record combined peak RSS.
Require at least 5% lower median wall time and all quality checks per
claimed regime. Include short demo, static title and cards, moving graphics,
footage, render-heavy effects, moving and static 4K, and Main10 gradients.
Alpha and odd dimensions must decline or fall back intact. No speed,
perceptual equivalence or physical encoder selection has been established.
