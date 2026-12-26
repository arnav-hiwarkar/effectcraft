# Shared rendering for AV1 WebM bitrate ladders

Experimental and off by default. This produces separate WebM files. Segmentation and streaming manifests remain outside the exporter. The changes described here have had source review only. Throughput, memory use, output equivalence and decoded quality are unmeasured.

## Queue setup

Set `EFFECTCRAFT_AV1_LADDER=1` for a native software queue. Use adjacent AV1 WebM modules on one item, bitrate control at 50 kbps or higher, strict footage, Errors Only logging and fresh absolute paths in one directory. Keep the same clock, crop, channels, profile, keyframe interval and other video settings. Vary the bitrate, output resize and soundtrack. RGB and alpha-only are eligible. Leave split output, Skip Existing, even groups, hardware encoding, GPU rendering, retained video history, storage quotas and overflow folders off.

The Rust entry point `export_av1_ladder` returns the first report and a prefix of private stages. Publish each stage at its own queue slot. Export any remaining suffix normally. Check both the staged count and actual publications, including when Stop or a late destination collision prevents delivery.

## What is shared

- For rates with the same picture as the first output, the normal movie pipeline retains its held pictures and render-ahead. Each encoder borrows the packed picture.
- With different pictures, sample and weave fields once, then crop once. Resize every output directly from that crop. A smaller first output can precede a larger one. An enlargement may reach twice the cropped width and height. A resize that shrinks one axis while enlarging the other ends the shared run. A matching size with a different active filter needs its own conversion.
- A distinct follower size and filter gets one set of packed planes, even when other rates intervene. Adjacent frames with the same known renderer key keep the packed inputs across batch boundaries. An unknown key requires fresh rendering unless the separate whole-picture proof below succeeds.
- Each bitrate has one continuous AV1 encoder. Every presentation tick advances every surviving encoder, including on a hold or keyframe. The first output encodes before its followers. Followers can run concurrently on existing Rayon workers. The owner accepts packets in queue order, verifies keyframe alignment and handles the original audio and WebM group boundaries.

The first report counts staged outputs, frame indices with parallel follower dispatch, and additional scaled pictures packed. The last counter excludes the first output's resize and unscaled inputs. Dispatch counts cannot establish simultaneous execution or speedup.

## Returning generated pictures

Matching sizes and active filters already share one pack across different rates. The remaining repeated work occurs across time. With a scaled follower, an A–B–A sequence used to draw A twice, resize it twice per distinct filter and pack it twice. The rate-only movie path has its own hold machinery.

Set `EFFECTCRAFT_TESSERA_HOLDS=1` alongside the ladder switch to reuse complete packed inputs across intervening pictures. The same feature is included in `EFFECTCRAFT_TESSERA=1`. Set the holds switch to `0` for the control. The scaled path reports `ladder source draws` and `certified ladder returns`. An ordinary adjacent hold bypasses both counters. A certified return can also cover an adjacent frame that had no ordinary renderer key.

The existing private-track proof compares generated CPU canvases at full resolution before output resizing. It requires a progressive, uncropped RGB job with an 8-bit project and render. A Main10 encoder can widen those inputs. Examples of refusals include visual footage, a deep source, expression-dependent transforms, motion blur on a participating layer and unproven matte dependencies. A qualifying audio-only layer keeps its own clock. On a refusal the ordinary draw path remains available.

Each proof compares up to 56 upcoming samples together with up to eight saved representatives. Class numbers expire with the proof. Re-evaluating the representatives gives the new samples a common reference even across mux groups. Retention requires another matching sample in the lookahead. The cache drops representatives absent from the next window. A long gap can therefore require another draw. A hit restores the leader and all active filter outputs together. Every AV1 controller still receives every index, including keys. No AV1 packet, float canvas or audio is kept by this cache.

Only the memory remaining after follower admission is available, capped at 32 MiB and the job cache budget. Charge the capacities of all retained planes and their owning structures to the memory accountant and any enabled retention credits. Changing the scale list clears the saved sets. If a mux reservation fails with saved pictures, release them, disable further retention and retry once. There is no wait for memory.

### Returning-picture disproof

The synthetic regression alternates two poses over 64 frames with a third pose for a single tick at the proof boundary. Three Main10 follower rates use two filters at one odd size. With adequate retention the prediction is three source draws and six follower packs, versus 64 draws and 128 packs with holds off. Require identical complete WebM files for the leader and every rate with reuse off, on and refused under a one-byte budget. This regression has not run.

Repeat with unique motion, cropped footage, deep projects, very long gaps, an animated overlay, low memory, 4K, audio, early Stop and a failed suffix. Record the full queue duration, peak memory, every output's timing, keys, decoded frames, counters and publication status. Reject any changed delivery. Even an ideal 64-to-3 reduction would require the eliminated work's stage to account for at least 94.4% of baseline time to approach 10× overall. Reject the throughput claim above one tenth of the matched control's wall time. All speed, equivalence and memory results remain unmeasured.

## Opt-in single-image super-resolution

Set both `EFFECTCRAFT_AV1_LADDER=1` and `EFFECTCRAFT_AV1_LADDER_SUPERRES=1` for the native software queue. Choose the render resolution explicitly. For example, render a 1920×1080 comp at half resolution, then request 640×360, 960×540 and several High 1920×1080 rates. The common draw remains 960×540. The exporter never reduces the requested render resolution itself. For 4K, put the largest output first to avoid charging its encoder to the additional follower budget.

For a High RGB enlargement of up to 2× in either or both axes, start from the ordinary bicubic result. Project it back to the cropped source pixel centres with a bilinear filter. Apply one damped correction in raster order, bounding each corrected RGB component by the local source range. Leave alpha and taps with partial coverage alone. The correction reuses the current output image and needs no residual frame. Matching rates borrow the same packed result. Every output encodes its full requested dimensions. This is pre-encode reconstruction. AV1's separate [in-loop super-resolution syntax](https://aomediacodec.github.io/av1-spec/#superres-params-syntax) stays unchanged.

Use `export_av1_superres_ladder` with an empty follower slice to reproduce an individual output. The host does this on a declined suffix. The queue keeps enlargements requiring reconstruction out of ordinary MP4 packet sharing and temporary packet history. An attached disk cache, external encoder, GPU, sink, timeline stage, non-strict job, other logging mode or non-bitrate request disables reconstruction. Low resizes, reductions and alpha-only outputs retain their usual filters. The ordinary `export_av1_ladder` API shares eligible enlargements with their original filters.

Count pre-encode back-projection passes in the first report. A pass can leave flat or transparent pictures unchanged. Compare every rate to its own solo export across keyframes. Compare reconstructed output to a full-render reference and ordinary bicubic separately. [Single-image reconstruction research](https://ieeexplore.ieee.org/abstract/document/6767267) discusses edge ringing. Inspect text, fine linework, transparent edges, motion and cuts. Reject on worse projection error, visible ringing, softer text or a VMAF loss over two points versus the full render at the same bitrate. No quality result is available yet.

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
| Ineligible or unique sizes | Verify ordinary fallback beyond 2×, on mixed-axis shrink and growth, incompatible settings or unsupported paths. Include one output and a pair as overhead controls. |

For the enlargement case, compare twelve serial reconstructed exports against the same twelve outputs sharing a draw. Only expensive common rendering and reconstruction can plausibly yield a 10× total win. With equal serial costs, the added eleven encoders and writes must fit in 20% of a single pass. Measure the normal ladder with the same image sizes separately. A full-size AV1 encoder still processes every tick.

The enlarged moving-footage control uses an odd crop, Main10, a large first output, mixed filters and nonadjacent rates with a common width-only enlargement. It checks source requests, reconstruction count, independent files against solo exports, cancellation and a declined oversized suffix. The separate projection control exercises an HDR edge and fractional coverage. Neither control has run.

The moving-footage test uses a resized first output followed by twelve larger rates. The admission test interleaves filters under a memory limit that only accommodates the third follower if the first conversion is shared. Both compare standalone files. Neither test has been run on this change.

The [one-input, multiple-output examples in NVIDIA's transcoding guide](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/ffmpeg-with-nvidia-gpu/) illustrate separate encoders sharing an input. The [Rayon parallel iterator documentation](https://docs.rs/rayon/latest/rayon/iter/trait.ParallelIterator.html) describes the worker operations used here. Neither source supplies performance evidence for this exporter.
