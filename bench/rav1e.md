# Rechecking the in-process AV1 encoder

Use Python 3.11+, Cargo and FFmpeg with libdav1d. From the repository root run

```sh
python3 bench/build_rav1e.py ./rav1e-recheck
./rav1e-recheck scene.y4m 10 8 6
```

Supply a short 30 fps Y4M clip, limited-range BT.709 progressive 8-bit 4:2:0 with even dimensions. The tool buffers the entire input and decode. Keep clips short, especially at 4K. Do not convert alpha or deep output for admission. The isolated build enables the existing optional large-encoder feature on the workspace pin. It does not apply experimental patches or change app dependencies.

Speed 0 denotes Craft. All rows time encoder creation, encoding, drain and drop, excluding source preparation, IVF framing and independent decode. Each sample is a single wall measurement. Compare like machines and repeat before using small differences. Quantizer order alternates which encoder goes first. The first and last points can be outside the common quality interval. The printed rate is candidate video bytes relative to Craft, speed is Craft time divided by candidate time. Higher speed and lower rate are better.

The scorer requires one packet per picture in presentation order, then decodes every packet through libdav1d with no frame duplication. It compares pooled PSNR independently for each plane. The existing software-bd integrator uses log bytes and log time on each common PSNR interval. Here the target rank is inverse quantizer, not a bitrate. Fewer than four points per curve in the intersection, reversed scores, or infinite PSNR produce HOLD for that plane. Do not silently discard those scenes. The screen cannot establish subjective parity, delivery bitrate behaviour or whole-export speed.

## When the work repeats

An encoder switch cannot explain 10× on the historical 1080p lab sweeps. Even granting each scene the slowest of six normal Craft timings and the fastest of twelve rav1e timings, the seven-scene [AV1b](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51940361078) geometric mean ceiling is 0.568×. The four-scene [AV1c](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51941795363) ceiling is 0.622×. The single best pair reaches 1.146× on textured overlays. These bounds ignore quality and exclude the two final profiling rows. They apply only to the measured configurations.

For repeated animation in one native AV1 MP4 export, try `EFFECTCRAFT_PERIOD_REPLAY=1` for silent complete loops or `EFFECTCRAFT_SPLICE_REPLAY=1` for recurring groups with gaps or live audio. The first also follows the exact-feature switch. Use quality mode, Main 8-bit RGB output, even dimensions, strict CPU rendering and no retained cache, external encoder or AV1 held-inter mode. A group starts with a shown key and must match every classified source frame. A changed interior frame disqualifies the group. A short tail stays fresh. The encoder timing receipt distinguishes planned frames from samples actually replayed.

Compare video sample bytes, sync points and timestamps with an ordinary export, seek from every key, and compare AAC payloads with a changing soundtrack. Measure through publication. Twenty identical complete groups can remove 19 of 20 group encodes, but a 10× wall gain would require render and encode to account for at least 94.74% of original wall time even with free planning. New motion, live footage, unclassified effects and memory pressure can erase that opportunity. No measured wall gain yet.
