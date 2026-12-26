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

## Independent groups on native hosts

Use the queue with `EFFECTCRAFT_TESSERA_EVEN_GROUPS=1` or call
`export_even_groups_async` with H.264 Auto. Independent groups restart
rate control at each keyframe interval. The reference for this mode is
an independent Balanced encode at the same bitrate and worker limits.
Continuous encoding can spend the bitrate differently across shots.

The exporter looks for a held card, repeating title or repeating motion
graphic. It compares the generated inputs at **every** display position
in every group with the same position in the first group. A one-frame
change near the end vetoes the entire shortcut. Only strict, settled CPU
jobs with supported generated layers, progressive 8-bit RGB and native
unpadded geometry qualify. A detached job can also carry an independent
audio-only layer. Video footage, per-frame logging and a configured
hardware encoder exclude the trial.

The movie must have at least eight complete groups of 2–64 frames each,
at most 4,096 frames and at most 3,840 × 2,160 pixels by area. There is
a 16 MiB packet capacity limit per candidate and a 384 MiB reservation
ceiling for the additional work. Cache and free-memory limits can
reduce that further. Failure to prove a repeat or reserve space keeps the
ordinary Balanced path. Fixed presets bypass the comparison.

The exporter renders each distinct pose in the first group once and
times two fresh encoders on these same planes. Speed can win only when
all three conditions hold.

1. Speed uses no more video payload or encode time than Balanced and is
   at least 1.3× faster or produces at least 10% fewer video bytes.
2. The built-in decoder produces identical active Y, Cb and Cr samples
   at every display time for two consecutive copies, including the
   transition between groups. Timing, keyframes, colour and dimensions
   must agree. This checks equality to Balanced on that decoder. It does
   not establish source fidelity or a perceptual score.
3. Proof, Speed and comparison time fit within 15% of the measured
   Balanced group time multiplied by the number of groups skipped.
   This serial estimate ignores parallelism, cache hits and I/O. The
   trial cost is already incurred when a late comparison rejects Speed.

The selected group supplies every video sample, even if Balanced wins.
The muxer keeps the full frame count and mixes audio on the original
timeline. This path bypasses disk packet history, so measure warm cache
runs separately. The receipt gives the class, group count, worker limit,
trial sizes and timings, decision reason and total selection time.
`timing.packet_replay` counts planned frames and successful mux writes
after the first group. These frames do not count as disk reuse.

## Continuous software decision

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
does no quality audit in continuous mode. The separate ranked forecast API needs concrete
presets for its rate and distortion points.

## How to challenge it

Compare Auto with both explicit choices, at identical bitrate, duration,
key interval, render path and CPU grants. Separate cold runs, disk-cache
hits and provider attempts. Check each decoded picture against the source,
especially chroma and edges around cuts. Compare actual video payload,
presentation times, audio alignment, stage times and whole-export wall.
A faster encode can leave wall time unchanged when rendering dominates.

Include generated cards, fixed titles and motion at HD and 4K. For the
independent path try 60 identical groups of 30 frames, then change only
one interior pose in the last group. Check that replay disappears and
the edit survives. Compare the complete file against fresh independent
Balanced, including audio and cold seeks across joins. Use a mixed demo,
footage, deep renders, heavy effects and odd dimensions as controls.
Keep alpha-preserving formats and Main10 outside H.264. No throughput,
fidelity or compression gain is established.
