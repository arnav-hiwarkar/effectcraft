# Testing x265 4.4 on short HEVC splices

**Unmeasured.** This offline probe calls an installed x265 executable. It changes no export provider or default. Failed experiments stop without a report. The current exporter remains available throughout.

## Inputs and scope

Use Python 3.11+, a trusted x265 4.4 CLI, and matching FFmpeg and ffprobe on PATH with HEVC decode, framehash, setts, libvmaf and PSNR. For ML runs supply an ML-enabled build with ONNX Runtime and its matching model directory. Supply all executables and models locally. Nothing is downloaded or redistributed. Record model rights, helper build flags, CPU allocation, runtime libraries and the EffectCraft revision alongside the results before considering distribution.

Use a fresh output directory on disk for each run. Allow room for per-arm elementary streams, clips, MP4s, logs, scores and up to one full raw clip of batch scratch. Use an immutable headerless progressive limited-range BT.709 planar 4:2:0 source in display order. Specify the actual frame rate, dimensions, frame count and sample format. For Main10 use low-aligned little-endian 16-bit words. The tool can check file length and decoded format but cannot infer the provenance, colour or original precision of raw bytes.

For example, from the repository root with a 180-frame cards render and the installed paths in the environment

```sh
for mode in splice intra normal; do
    python3 bench/x265_splice.py cards.yuv "cards-$mode" --scene cards --mode "$mode" \
        --x265 "$X265" --models "$MODELS" --width 1920 --height 1080 \
        --format yuv420p --frames 180 --fps 30000/1001
done
for mode in vfr batch; do
    python3 bench/x265_splice.py cards.yuv "cards-$mode" --scene cards --mode "$mode" \
        --x265 "$X265" --width 1920 --height 1080 \
        --format yuv420p --frames 180 --fps 30000/1001
done
```

## What the arms measure

| Mode | Base | Candidate |
| --- | --- | --- |
| splice | Cold x265 for each closed group, ML off by default | Same process pattern with ML requested for every group |
| intra | One all-intra encode | Same with ML requested |
| normal | One encode, maximum key interval 250 | Same with ML requested |
| vfr | Cold groups of unmodified pictures | Cold groups of adjacent byte-identical pictures collapsed within each group |
| batch | Same compact cold groups as the VFR candidate | Single compact encode with forced key pictures at the same cuts |

The [4.4 release notes](https://x265.readthedocs.io/en/master/releasenotes.html) report up to about 1.9× on all-intra. The [CLI](https://x265.readthedocs.io/en/master/cli.html) limits prediction to I-frames. Even at that factor, at least 35.2% of baseline time must be accelerated to reach 1.2× overall. Inspect every encoder log for effective settings and independent evidence of ML execution. An accepted option or a changed bitstream alone cannot establish activation. Stop ML evaluation on missing rights or uncertain activation.

Timed modes disable B pictures on both arms. Every splice starts with a fresh picture even across a continuing hold. Timescale v1 records a rate for each change in run length, including the last run. The original frame interval is one encoder tick. Batch key indices count compact pictures. The [raw CLI stream](https://x265.readthedocs.io/en/master/x265.html) needs separate sample timing. The runner writes MP4 via [setts](https://ffmpeg.org/ffmpeg-bitstream-filters.html#setts) using the same durations. This tests the combined workflow. Correct MP4 timing does not establish how x265 internally used its VFR input.

Every cut must decode independently and match sequential decode by per-frame hash. For batch the verifier cuts raw bytes at observed packet offsets without injecting headers. For MP4, [ffprobe](https://ffmpeg.org/ffprobe.html#Main-options) checks every PTS, DTS, duration, required sync point and the end time using rational arithmetic. FFmpeg playback at source cadence must reproduce the expected expansion of the decoded hashes. Separately seek in the resulting MP4s in target players immediately before, at and after cuts and through the last hold. Check audio sync with a real muxed audio track before integration. The probe writes video only.

## Falsification matrix

Run each scene separately. Keep failures and unsupported cases visible.

| Scene label | Regime and disproof |
| --- | --- |
| demo, title, cards | Mixed, fine text and held graphics. Check coloured edges, interrupted holds and a final partial group. |
| moving, footage, heavy | Unique animation, camera noise and effects. Scan and packing overhead may dominate. Render cost is outside this probe. |
| cards4k, moving4k, footage4k | UHD holds and motion. Repeat separately with `--threaded-me` on both arms to expose the reported regression. Record CPU clocks and memory pressure. |
| deep | Use `--format yuv420p10le` on true SDR Main10 input. Include a single low chroma bit change. Reject a decoder depth change. |
| alpha, odd | Unsupported controls. Refuse RGBA or odd dimensions. Never flatten, crop or pad a control for admission. |
| short | One frame, one full group, group plus one, and holds straddling two groups. Also include more than ten groups for the startup hypothesis. |

Use `--splice` 4, 8, 16 (default) and 30 separately. At 16, perfect holds can reduce picture count by 16×. Each retained picture is expensive and all source bytes still need inspection. Fewer than ten input pictures per retained picture rules out a 10× gain from count alone under uniform cost. More than ten groups and over 90% baseline startup time are necessary for a 10× gain from startup removal alone. Measure both hypotheses independently. Do not multiply ratios across modes.

## Reading results

The default is five alternating pairs at medium, QP 27, CTU 64 and threaded motion estimation off. Use the same machine, inputs and thread allocation across pairs. The timer includes input packing, schedule creation, cold launches, encode, drain, join where needed, and timed-mode MP4 mux. It excludes preflight, independent decode, scoring and verification-only batch cuts. Report paired median base time divided by candidate time. A 600-second subprocess timeout, unsupported helper, missing scorer or decode mismatch invalidates the run.

Read `manifest.json`, each arm's `metrics.json`, encoder logs and `report.json`. The screen rejects median speedup below 1.2× or any pair with over 2% growth in elementary or delivered bytes, over 0.1 mean [VMAF](https://ffmpeg.org/ffmpeg-filters.html#libvmaf) loss, over one point of VMAF loss on any frame, or over 0.1 dB pooled PSNR loss on any plane. A rejection is reported in JSON. A surviving run still requires review. Repeat at multiple QPs over a common quality range before drawing rate-distortion conclusions. No result here establishes whole-export speed or superiority to EffectCraft's built-in encoder.
