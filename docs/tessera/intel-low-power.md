# Intel VAAPI probe reuse on Linux

Select one explicit trial in the CLI, for example
`--video-helper vaapi-surface-lp4-vbr=/absolute/path/to/hwencode-provider`
or `--video-helper vaapi-surface-std4-cqp=/absolute/path/to/hwencode-provider`.
Use an Intel render node such as `EFFECTCRAFT_HW_RENDER_NODE=/dev/dri/renderD128`
and set `EFFECTCRAFT_HW_FFMPEG=/absolute/path/to/ffmpeg` as described in the
[provider requirements](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md).
Leave `EFFECTCRAFT_HW_RATE` and `EFFECTCRAFT_HW_BFRAMES` unset.

Both `lp1` through `lp7` and `std1` through `std7` request a level.
The first group requests low power, the second disables it. The driver may
lack a requested combination. Power, effective level and actual surface
allocation are unmeasured. Older `vaapi-lp4` style trials still use bitrate
and independent probe inputs.

| Profile | Input | VBR with explicit bitrate | CQP with project quality |
| --- | --- | --- | --- |
| H.264 High | NV12 | candidate | refused |
| HEVC Main | NV12 | candidate | candidate |
| HEVC Main 10 | P010 LE | candidate | candidate |

Use progressive limited Rec. 709 with even dimensions and no alpha. CQP
requires a key interval of at least two. The host verifies the requested
luma QP in the live probe and enforces the existing publication guard for
both modes, within 5% of the planned video bytes. Output bytes may change.

The helper writes one black picture to the encoder process. The filter
graph repeats the uploaded picture ten times. The encoder still processes
eleven pictures, with three packets checked and eight pictures of delay.
The first movie picture must start a fresh IDR. An unsupported filter,
missing packet evidence or conflicting queue receipt fails the trial.
No movie picture is repeated by this probe.

`EFFECTCRAFT_VAAPI_ASYNC` accepts 1 (trial default), 2 or 4. The requested
extra frames equal that depth plus two, charged at visible size against
128 MiB. At 3840×2160 Main 10 use 1 or 2. This limit excludes driver
padding, codec references and internal filter storage.

Compare against the same bitrate trial at the same level, async depth and
render node. Measure open time separately from total export time, compare
decoded output and sizes, and record driver and firmware. For CQP, use
generic VAAPI CQP as a reference and report the change in requested power
and level. A smaller probe input alone cannot establish faster encoding.
