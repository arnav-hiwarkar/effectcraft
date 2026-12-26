# Rechecking the in-process AV1 encoder

Use Python 3.11+, Cargo and FFmpeg with libdav1d. From the repository root run

```sh
python3 bench/build_rav1e.py ./rav1e-recheck
./rav1e-recheck scene.y4m 10 8 6
```

Supply a short 30 fps Y4M clip, limited-range BT.709 progressive 8-bit 4:2:0 with even dimensions. The tool buffers the entire input and decode. Keep clips short, especially at 4K. Do not convert alpha or deep output for admission. The isolated build enables the existing optional large-encoder feature on the workspace pin. It does not apply experimental patches or change app dependencies.

Speed 0 denotes Craft. All rows time encoder creation, encoding, drain and drop, excluding source preparation, IVF framing and independent decode. Each sample is a single wall measurement. Compare like machines and repeat before using small differences. Quantizer order alternates which encoder goes first. The first and last points can be outside the common quality interval. The printed rate is candidate video bytes relative to Craft, speed is Craft time divided by candidate time. Higher speed and lower rate are better.

The scorer requires one packet per picture in presentation order, then decodes every packet through libdav1d with no frame duplication. It compares pooled PSNR independently for each plane. The existing software-bd integrator uses log bytes and log time on each common PSNR interval. Here the target rank is inverse quantizer, not a bitrate. Fewer than four points per curve in the intersection, reversed scores, or infinite PSNR produce HOLD for that plane. Do not silently discard those scenes. The screen cannot establish subjective parity, delivery bitrate behaviour or whole-export speed.
