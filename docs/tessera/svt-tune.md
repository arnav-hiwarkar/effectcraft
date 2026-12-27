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
