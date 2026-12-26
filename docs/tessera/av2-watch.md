# AV2 delivery watch

**Stop at the offline probe.** No AV2 export option, automatic selection, package installation or application dependency. No speed, size or playback measurements yet.

[AOMedia released AV2](https://aomedia.org/press%20releases/Alliance-for-Open-Media-Releases-AV2-Codec/) and publishes the [v1.0.0 specification](https://av2.aomedia.org/index.html). At review, the [SVT-AV2 project](https://github.com/AOMediaCodec/SVT-AV2) described v0.1-rc2, random access as the supported mode, changing interfaces, missing colour description and HDR metadata, and a downstream FFmpeg patch series. An IVF file decoded by the reference tool only establishes a lab round trip.

## When to reopen

Require evidence for all three before spending an implementation lane on delivery.

1. A numbered upstream FFmpeg release lists AV2 transport and SVT-AV2 encoding. Record the release, installed versions and a successful encode, mux and independent decode using that release. A patched binary alone leaves this closed.
2. A stable target browser ships support for the intended container and codec. Record OS, browser build, profile and hardware. Query [MediaCapabilities](https://developer.mozilla.org/en-US/docs/Web/API/MediaCapabilities/decodingInfo), then play and seek in an actual file with audio, including the first and last sync points. Verify dimensions, colour, timestamps, dropped frames and audio alignment. Require an SDR colour signalling path before offering SDR delivery.
3. Against the intended AV1 route, reproduce either at least 10% fewer payload bytes at matched quality without an encode slowdown, or at least 1.5× faster encoding with no more than 2% extra payload. These are proposed investigation thresholds. Require a multi-point quality sweep, chroma and fine-text review, and repeated full exports on the actual target before changing defaults. A 10× export claim needs paired wall times through publication. Even free encoding cannot achieve it if over 10% of wall time remains.

## One-clip probe

Use a controlled Linux runner, Python 3.11+, and preinstalled, trusted, immutable native executables. Provide independently recorded SHA-256 pins. Keep the executables and dynamic libraries on a fixed system image. The recorder pins executable files only. Supply an existing short moving Y4M clip, 4–48 progressive frames at exactly 30 fps, limited-range BT.709, 8-bit I420. Use even dimensions from 64×64 to 3840×2160. Keep at least 4 GiB free on a disk-backed scratch volume. Do not use a RAM-backed temporary directory.

```sh
python3 tools/av2_watch.py moving.y4m --scratch "$HOME/workspace" \
  --svtav2 "$SVTAV2" "$SVTAV2_SHA256" \
  --avmdec "$AVMDEC" "$AVMDEC_SHA256" \
  --ffmpeg "$FFMPEG" "$FFMPEG_SHA256"
```

Use the AVM v1.0.0 reference decoder and an FFmpeg build with libsvtav1, libdav1d and libvmaf. The standalone SVT-AV2 CLI bypasses the need for a patched FFmpeg build in this experiment.

* Verify configuration, time a cold M5 CRF 140 encode and repeat with reconstruction enabled. Require identical IVF files and an AVM decode matching every reconstructed sample in display order. Charge IVF packet payload only.
* Search SVT-AV1 preset 8 over integer CRF 0–63. Decode with dav1d. Compare each decode with the same source using [libvmaf](https://ffmpeg.org/ffmpeg-filters.html#libvmaf), distorted first, vmaf_v0.6.1, arithmetic mean of all frames. Require the actual measured AV1 score within 0.5 VMAF and reject search reversals. A gap is inconclusive. No interpolation or quantizer equivalence.
* Exit 0 means a measurement only. JSON `speed` is AV1 elapsed divided by AV2 elapsed. `payload_ratio` is AV2 bytes divided by AV1 bytes. Process startup and IVF writing are timed. The verification encode, decode, metric and search overhead are excluded from each timing. Different CLI overheads and encoder defaults limit comparisons on short clips. This is a comparison with installed SVT-AV1, separate from the Craft AV1 results in [the rav1e lab](../../bench/rav1e.md).
* A missing capability, unexpected IVF tag or clock, bad reconstruction, short decode, incomplete score, or timeout returns nonzero. A HOLD must never supply a speed ratio. The subprocess budget is 120 seconds per call and 300 seconds shared. An unsupported command can fail before any output. Preserve the stage and tool pins. Every outcome leaves `eligible_for_export` false.

## Corpus and falsification

Start with moving. If the first comparison merits a wider study, use demo for gradients, title and cards for fine strokes, camera footage for motion, heavy texture for rate stress, and native 4K for memory and throughput. Keep each regime separate and report geometric mean and worst scene. Reject alpha, deep and odd input in this probe before encoding. A refusal describes probe scope only. A source already stripped of alpha, depth or colour metadata cannot establish support for its original format. None of these cases has been measured in this round.
