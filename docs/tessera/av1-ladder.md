# Shared rendering for AV1 WebM bitrate ladders

Experimental and off by default. This produces separate WebM files. Segmentation and streaming manifests remain outside the exporter. The changes described here have had source review only. Throughput, memory use, output equivalence and decoded quality are unmeasured.

## Queue setup

Set `EFFECTCRAFT_AV1_LADDER=1` for a native software queue. Use adjacent AV1 WebM modules on one item, bitrate control at 50 kbps or higher, strict footage, Errors Only logging and fresh absolute paths in one directory. Keep the same clock, crop, channels, profile, keyframe interval and other video settings. Vary the bitrate, output resize and soundtrack. RGB and alpha-only are eligible. Leave split output, Skip Existing, even groups, hardware encoding, GPU rendering, retained video history, storage quotas and overflow folders off.

The Rust entry point `export_av1_ladder` returns the first report and a prefix of private stages. Publish each stage at its own queue slot. Export any remaining suffix normally. Check both the staged count and actual publications, including when Stop or a late destination collision prevents delivery.

## What is shared

- For rates with the same picture as the first output, the normal movie pipeline retains its held pictures and render-ahead. Each encoder borrows the packed picture.
- With different pictures, sample and weave fields once, then crop once. Resize every output directly from that crop. A smaller first output can precede a larger one. Neither may exceed the crop. A matching size with a different active filter needs its own conversion.
- A distinct follower size and filter gets one set of packed planes, even when other rates intervene. Adjacent frames with the same known renderer key keep the packed inputs across batch boundaries. An unknown key requires fresh rendering.
- Each bitrate has one continuous AV1 encoder. Every presentation tick advances every surviving encoder, including on a hold or keyframe. The first output encodes before its followers. Followers can run concurrently on existing Rayon workers. The owner accepts packets in queue order, verifies keyframe alignment and handles the original audio and WebM group boundaries.

The first report counts staged outputs, frame indices with parallel follower dispatch, and additional scaled pictures packed. The last counter excludes the first output's resize and unscaled inputs. Dispatch counts cannot establish simultaneous execution or speedup.

## Bounds and fallback

Admission stops at the first incompatible output, after 15 followers, or when the estimated additional working set exceeds one quarter of available memory, capped at 320 MiB. Unknown free memory uses that cap. Each encoder pays for its own padded working set. The first user of each distinct resize pays for its float scratch, including the intermediate surface on large bicubic reductions. Prefix removal releases unused planes before their permits.

Worker admission is nonblocking. A single worker, a refused grant or low packet headroom falls back to serial encoding. Parallel batches divide unused space in the 64 MiB follower video group before dispatch. An unexpectedly large packet can exceed its share. An encoder, packet, credit or write failure discards that stage and all later stages, including any speculative encoding. Those jobs may incur a second render. Audio, file buffers, codec internals and the first output have separate costs. Slow storage can delay cancellation.

## How to challenge a 10× claim

Compare the whole queue against both ordinary continuous exports and the prior ladder on identical inputs, hardware, thread counts and cache state. Include fallback, audio, final writes, publication and cleanup. Alternate run order. Record per-scene wall time, peak resident memory, footage requests, scaled picture counts, parallel dispatches, staged and published counts, worst regression and geometric mean. Separate cold and warm runs.

Twelve rates at one additional resolution can reduce twelve follower conversions to one per changing picture. The codec still processes twelve histories. If conversion were the only improvement, a 12× reduction in that stage would require at least 98.2% of the old wall time in that stage to reach 10× overall. Measure rendering, scaling, encoding and storage separately before attributing any win. In a conventional ladder with one rate per distinct size, conversion sharing alone saves nothing.

| Regime | Disproof or control |
| --- | --- |
| Demo, title, held cards | Count packs across holds and a hard cut. A stale picture or missing presentation tick fails. |
| Moving noise, footage, precomps | Compare one source pass and every output against its own continuous reference through several keyframes. Test the smallest output first. |
| Heavy effects, 4K | Compare an expensive common draw with cheap renders. Include declined suffixes and memory pressure. |
| Odd sizes, 10-bit, matte | Cross both filters at one size. Compare full files and independently decoded planes, timing, colour and keyframes. |
| Audio | Mix silent, identical and distinct Opus recipes at fractional frame rates. Check end trim and interleave. |
| Failure controls | Exercise one worker, denied mux credits, Stop, short writes and destination collisions. Check cleanup and publication order. |
| Ineligible or unique sizes | Verify ordinary fallback on upscales, incompatible settings or unsupported paths. Include one output and a pair as overhead controls. |

The moving-footage test uses a resized first output followed by twelve larger rates. The admission test interleaves filters under a memory limit that only accommodates the third follower if the first conversion is shared. Both compare standalone files. Neither test has been run on this change.

The [one-input, multiple-output examples in NVIDIA's transcoding guide](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/ffmpeg-with-nvidia-gpu/) illustrate separate encoders sharing an input. The [Rayon parallel iterator documentation](https://docs.rs/rayon/latest/rayon/iter/trait.ParallelIterator.html) describes the worker operations used here. Neither source supplies performance evidence for this exporter.
