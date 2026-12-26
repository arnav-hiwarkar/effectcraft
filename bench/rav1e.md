# Rechecking the in-process AV1 encoder

Use Python 3.11+, Cargo and FFmpeg with libdav1d. From the repository root run

```sh
python3 bench/build_rav1e.py ./rav1e-recheck
./rav1e-recheck scene.y4m 10 8 6
```

Supply a short 30 fps Y4M clip, limited-range BT.709 progressive 8-bit 4:2:0 with even dimensions. The tool buffers the entire input and decode. Keep clips short, especially at 4K. Do not convert alpha or deep output for admission. The isolated build enables the existing optional large-encoder feature on the workspace pin. It does not apply experimental patches or change app dependencies.

Speed 0 denotes Craft. All rows time encoder creation, encoding, drain and drop, excluding source preparation, IVF framing and independent decode. Each sample is a single wall measurement. Compare like machines and repeat before using small differences. Quantizer order alternates which encoder goes first. The first and last points can be outside the common quality interval. The printed rate is candidate video bytes relative to Craft, speed is Craft time divided by candidate time. Higher speed and lower rate are better.

The scorer requires one packet per picture in presentation order, then decodes every packet through libdav1d with no frame duplication. It compares pooled PSNR independently for each plane. The existing software-bd integrator uses log bytes and log time on each common PSNR interval. Here the target rank is inverse quantizer, not a bitrate. Fewer than four points per curve in the intersection, reversed scores, or infinite PSNR produce HOLD for that plane. Do not silently discard those scenes. The screen cannot establish subjective parity, delivery bitrate behaviour or whole-export speed.

## Measured result on the workspace pin

**Keep Craft as the default.** [Fork lab 52010971382](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/52010971382) at `26ca5b61b43f93ca85f744840e8302a9ded26c08` produced 208 quantizer measurements with finite decoded Y/U/V scores. The four-worker runner used the workspace's unpatched Craft pin and rav1e 0.8.1 through its existing low-latency wrapper. Each comparison integrates on the shared Y-PSNR interval. A cell gives **encoder speed × / rate change %**. The mean weights scenes equally and uses geometric means of ratios.

| Source | Speed 10 | Speed 8 | Speed 6 |
|---|---:|---:|---:|
| Demo | 1.593 / +95.6 | 0.907 / −3.9 | 0.495 / −18.9 |
| Title | 1.136 / +4.1 | 0.606 / −6.0 | 0.351 / −15.3 |
| Cards | 1.565 / +229.1 | 0.815 / −4.0 | 0.484 / −9.6 |
| Moving | 1.359 / +144.2 | 0.592 / −0.04 | 0.351 / −14.1 |
| Grid through ProRes | 1.158 / +147.3 | 0.548 / −20.7 | 0.323 / −28.0 |
| Mandelbrot | 1.129 / +102.5 | 0.534 / +17.7 | 0.319 / +1.0 |
| **Mean, 20 frames each at 640×360** | **1.309 / +108.4** | **0.653 / −3.5** | **0.381 / −14.6** |
| Cards, 4 frames at 3840×2160 | 1.267 / +107.4 | unmeasured | unmeasured |

Including 4K, speed 10 averages 1.303× with +108.3% rate. The fastest point on this table that stays within +2% rate is 0.907×. Even selecting the fastest qualifying preset separately for each 360p scene gives only 0.600×. No 4K candidate clears the rate limit. The fastest preset disproves a blanket claim that rav1e is always slower. It also fails the rate test in every scene.

The grid is synthetic footage and Mandelbrot stresses texture. Natural camera footage and heavy project rendering remain unmeasured. Decoder scores do not establish subjective parity. Of 57 per-plane comparisons, 13 chroma results are HOLD. Both chroma planes in the demo lack overlap, both in the title have reversals, and grid V at speed 6 lacks overlap. There is no combined all-plane verdict. This experiment measures neither a patched Craft build nor the subsequent replay change.

## When the work repeats

An encoder switch cannot explain 10× on the historical 1080p lab sweeps. Even granting each scene the slowest of six normal Craft timings and the fastest of twelve rav1e timings, the seven-scene [AV1b](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51940361078) geometric mean ceiling is 0.568×. The four-scene [AV1c](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51941795363) ceiling is 0.622×. The single best pair reaches 1.146× on textured overlays. These bounds ignore quality and exclude the two final profiling rows. They apply only to the measured configurations.

For repeated animation in one native AV1 MP4 export, try `EFFECTCRAFT_PERIOD_REPLAY=1` for silent complete loops or `EFFECTCRAFT_SPLICE_REPLAY=1` for recurring groups with gaps or live audio. The first also follows the exact-feature switch. Use quality mode, Main 8-bit RGB output, even dimensions, strict CPU rendering and no external encoder or AV1 held-inter mode. For exact poses beyond plain solids, also set `EFFECTCRAFT_TESSERA_HOLDS=1` with splice replay. A group starts with a shown key and must match every classified source frame. A changed interior frame disqualifies the group. A short tail stays fresh. The encoder timing receipt distinguishes planned frames from samples actually replayed.

The queue may attach its disk cache. Test with a new cache, then export again with the same cache. Any scheduled disk reuse takes precedence over in-memory replay. During in-memory replay, the writer seals the previous group and resumes capture at the next fresh frame. An undrawn picture adds no new cache record. In the timing report compare `packet_replay.muxed_frames` against `packet_replay.planned_frames`, and inspect `reused_frames` separately for disk hits. For a standalone test of the in-memory route set `EFFECTCRAFT_TESSERA_REPEATS=0` so disk group repeats do not preempt it.

Compare video sample bytes, sync points and timestamps with an ordinary export, seek from every key, and compare AAC payloads with a changing soundtrack. Measure through publication. Twenty identical complete groups can remove 19 of 20 group encodes, but a 10× wall gain would require render and encode to account for at least 94.74% of original wall time even with free planning. New motion, live footage, unclassified effects and memory pressure can erase that opportunity. No measured wall gain yet.

## Main 10-bit held pictures

Measure this separately with `EFFECTCRAFT_AV1_HOLDS=1`, software constant-quality AV1 MP4 or WebM, a key interval of at least three and no retained disk cache. Compare against the previous build with holds also enabled. Turning holds off changes the encoded stream. The encoder now keeps one tightly packed immutable 10-bit input or moves a temporary conversion into its reserved storage. Unshared borrowed planes and overallocated vectors still use the copy path. An identity miss compares all three planes. A new group discards the previous reference.

At 3840×2160, avoiding one copy saves 24,883,200 bytes of payload per qualifying inter picture. That is an arithmetic estimate. Compare output samples, decoded frames, display counts, peak memory and wall time on static cards, changing footage and an odd-size chroma pulse. A producer that needs to mutate a shared input may copy it elsewhere. This change has no measured speed or memory result.

For a separate, operator-installed SVT-AV2 comparison, see the [AV2 watch probe and reopening criteria](../docs/tessera/av2-watch.md). Its control is SVT-AV1 and its results cannot be pooled with these Craft measurements.
