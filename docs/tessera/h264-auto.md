# Automatic H.264 effort

Set `"h264Preset":"auto"` on an H.264 output through `renderQueue.add`
or `renderQueue.setOutputModule`. The equivalent Rust value is
`H264Preset::Auto`. Omitted settings still use Balanced. Keep a fixed
preset if exports on different machines must use the same effort.

An explicitly configured external encoder gets its usual opportunity.
The provider owns its tuning. If it declines before accepting input, the
software attempt uses its own CPU allocation. A failure after submission
still follows the ordinary failure rules. The export report and render
log give the provider or the software choice in `timing.encoder`.

## Software decision

The exporter scans at most 16 layers, with no probe render. It takes one
decision before opening the encoder and looking up compressed packets.
The disk key uses the resolved preset, so a previous explicit Speed
export can match Auto resolving to Speed. A different choice starts
a separate packet history. One choice covers all groups and restarts.

Speed requires at least four frames, progressive RGB, native unpadded
geometry, an 8-bit render and plain solid layers without effects, proxies,
masks or expressions. All layers count, even a title that appears only
on the last frame. The position classification describes the property
keys. Trims can still introduce cuts.

| Scene | Minimum target bits per coded pixel | Minimum megapixels per second per slice worker |
| --- | ---: | ---: |
| Plain solids | 0.10 | 12 |
| Solids with position keys | 0.20 | 24 |

Both conditions must hold. Pixel demand is coded area times output frame
rate. Divide the nominal video bitrate in bits per second by that demand
for the first column. Divide demand by the smaller of slice count and
available encoder workers for the second. For example, at 1080p30 and
10 Mb/s the target is about 0.161 bits per pixel. Two workers carry
31.1 MP/s each. Plain cards select Speed and position-keyed cards retain
Balanced. With eight workers both retain Balanced.

These experimental thresholds predict pressure. Speed disables B-frames
and can change payload, quality and frame ordering. VBR settings, frame
count, audio and requested timing stay the same. The automatic policy
does no quality audit. The separate ranked forecast API needs concrete
presets for its rate and distortion points.

## How to challenge it

Compare Auto with both explicit choices, at identical bitrate, duration,
key interval, render path and CPU grants. Separate cold runs, disk-cache
hits and provider attempts. Check each decoded picture against the source,
especially chroma and edges around cuts. Compare actual video payload,
presentation times, audio alignment, stage times and whole-export wall.
A faster encode can leave wall time unchanged when rendering dominates.

Include generated cards and motion at HD and 4K. Use a mixed demo, titles,
footage, deep renders, heavy effects and odd dimensions as Balanced
controls. Use alpha-preserving formats and Main10 as separate controls
outside H.264. No throughput, fidelity or compression gain is established.
