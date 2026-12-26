# Matching video size in the hardware export experiment

**Unmeasured prototype.** The experiment gives the operator a quality control to
sweep on Apple hardware. It does not automatically match a file size. It changes
neither the regular application nor saved render settings.

## Why compare at equal bytes?

In the earlier virtual M1 trial (run 51942919985, app 3c3ffb13c), VT movies
occupied only 14.8–21.0% of the corresponding software file sizes. The decoded
pictures lost quality against a separately rendered, lossy ProRes 4444 XQ proxy.

| Scene | H.264 average PSNR change | HEVC average PSNR change |
| --- | ---: | ---: |
| Title | −4.591 dB | −3.969 dB |
| Moving | −2.023 dB | −1.173 dB |

There was no 4K title reference. Across title, moving and 4K title, geometric
mean speedups from three fixed-order runs per scene were 1.872× and 13.097×
respectively for H.264 and HEVC. The measurements predate the hardware branch
base 46b4f4f5b. Warmup drift and helper memory excluded from RSS limit their use.

The existing helper requests an average bitrate and attempts a one-second peak
limit at 1.5 times that rate. The peak setter can fail without ending the job.
The evidence leaves open both why the encoders spent different amounts and how
much distortion remains at comparable sizes. A quality target might allow more
bits for detailed frames and sharp text. A uniform multiplier derived from the
old file sizes would assume the same response across content and codecs.

## Requesting one point

The headless example accepts an optional final argument after the software
bitrate. For example, these three invocations specify H.264 for the same input.

```text
hardware_export - project.ecproj "Comp 1" software.mp4 h264 15000
hardware_export HELPER project.ecproj "Comp 1" average.mp4 h264 15000
hardware_export HELPER project.ecproj "Comp 1" quality.mp4 h264 15000 --vt-quality-permille=800
```

Use the path of the standalone helper in place of `HELPER`. Repeat separately
with `hevc`. VT receives the integer point (1–1000) divided by 1000.
The example point is illustrative. It has no equivalence to a software quality
scale. In the third invocation 15000 kbps is the software fallback setting only.
There is no simultaneous average or peak bitrate request.

The host passes the point at launch so the helper can probe just that mode per
codec. The VideoToolbox device must advertise `vt_quality_permille` in the same
capability entry that covers profile, depth and dimensions. In this experimental
v1 extension, `encode.open` carries that integer and `bitrate_kbps: 0`. The helper
refuses mixed settings and requires the point to agree with its probe. Ordinary
bitrate messages omit the extension and retain their positive bitrate.

The probe, configuration-picture session and actual encoder must all accept
the `Quality` CFString property, prepare successfully, report hardware use and
read the requested value back within single-precision rounding tolerance.
Unsupported keys, unavailable readback and coarser quantization can therefore
exclude a device. A successful `encode.opened` must echo the exact integer and
report `hardware: true`. The host rejects a missing, changed or unsolicited
point. Look for both the hardware encoder marker and `VT quality 800/1000` in
the render log. A successful export alone can mean software fallback.

The existing pre-frame refusal path logs the reason and uses the original
software codec and bitrate. Cancellation remains cancellation. Failures after
submission abort the movie. H.264 High and HEVC Main remain distinct, with the
same limited Rec. 709 8-bit 4:2:0 planes, closed GOPs and no frame reordering.
The usual configuration and packet validation stays in force.

## Future decision procedure

1. Use identical inputs, settings, frame counts, audio and timestamps. Verify
   the hashes of the exact pre-encode YUV planes. Keep the original VT bitrate
   encode as a control and the software encode as the size and quality reference.
2. For each scene and codec, sum the video sample lengths. Sweep several quality
   points, bracket the software byte count and refine between observed points.
   Retain the closest match by bytes before inspecting quality. Report video bytes,
   whole-file bytes, point, calibration cost and any nonmonotonic response. Reject
   comparisons outside ±5% of software video bytes or with fallback. Also compare
   the legacy VT rate curve at matched bytes where possible.
3. Decode every frame against the original planes. Report per-plane and combined
   PSNR, worst frames, visible edge damage, timing, seek and colour checks.
   Reject any decode, metadata, frame, hardware or settings mismatch. Stop
   promotion for visible damage or an average PSNR loss above 0.5 dB on any
   matched scene versus software.
4. Alternate at least five timed pairs at the fixed points, recording end-to-end
   wall time and combined app and helper memory. Require a lower median wall time
   than software for each codec. Keep search cost separate and include it in any
   claim about automatic matching. There is no such claim for this prototype.
