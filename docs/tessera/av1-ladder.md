# Shared rendering and packet reuse for AV1 WebM outputs

Exact sharing is automatic for eligible native queue outputs. Quality-changing reconstruction remains experimental and opt-in. This produces separate WebM files. Segmentation and streaming manifests remain outside the exporter. The changes described here have had source review only. Throughput, memory use, output equivalence and decoded quality are unmeasured.

## Queue setup

Leave `EFFECTCRAFT_AV1_LADDER` unset or set it to `1` for sharing. Set it to `0` to compare independent exports. Any other explicit value also disables sharing. Use adjacent AV1 WebM modules on one item, Errors Only logging and fresh absolute paths in one directory. Keep the same clock, crop, channels, profile, keyframe interval and other video settings. RGB and alpha-only are eligible. Split output, Skip Existing, even groups, hardware encoding, deferred device readbacks and active storage quota routing remain excluded. An overflow directory alone cannot redirect a file without an active quota provider.

| Video mode | What can vary |
| --- | --- |
| Target bitrate of at least 50 kbps, live timeline | Bitrate, compatible output resize and soundtrack |
| Constant quality or replayed bitrate history | Soundtrack only |
| Standalone call with retained history and no shared renderer choice | Soundtrack only |

All modes allow distinct delivery names and paths. A queue with a disk cache checks the first actual range before starting a second bitrate controller. A complete fresh range starting at zero supplies all the inputs. A replay can only feed copies of the same video. Stop at the first incompatible module and retry the suffix in order. Only the leader records a new persistent video history. Its scaled path submits every packet and carries the original file-read record across adjacent holds. A certified returning pose must have a complete, self-contained record to be saved when logging reads.

The Rust entry point `export_av1_ladder` returns the first report and a prefix of private stages. Publish each stage at its own queue slot. Export any remaining suffix normally. Check both the staged count and actual publications, including when Stop or a late destination collision prevents delivery.

## Native caller audit

The queue creates `fanout::Stages` for each item, including short jobs. A configured CLI helper is ineligible for WebM. Its wrapper now forwards WebM staging and preserves the leader's software fallback diagnostic. MP4 still negotiates independently. The deadline exporter retains its own delivery policy. Its ladder switch is separate from the temporary history switch. The host's `FileExporter::export_fanout` forwards the shared renderer decision, caches, accelerator, output list and stop flag. The WebM exporter makes the final admission decision. The ordinary desktop Render action requests strict footage. The automation command defaults to allowing missing media. That setting remains unchanged.

- A queue allowing missing media can share simultaneous outputs only after a walk of the reachable generated graph. Inspect hidden layers and nested compositions too. Refuse proxies, footage including audio, expressions, essential overrides, text, unrecognized effects and over 4096 visited layers. Allowed effects are Fast Box Blur, Glow and Drop Shadow. This exception grants no cross-time reuse or persistent history.
- An attached accelerator can coexist with CPU selection. When a resize differs and Auto has not settled, use the existing first-frame probe. Under 12 frames Auto chooses the project's renderer without timing. A CPU selection permits the normal scaled path.
- A GPU selection can share identical video and same-resize rates through ordinary device conversion. A different resize requires both paths to use float images. Examples include actual crops, woven fields and logged deep Main10. Two enabled resizes also qualify when device scaling is unavailable. Stop before changing a direct planar or device-filtered output into CPU conversion.
- Nested compositions and deep sources can share a live draw across outputs. The narrower proof for recurring poses still applies separately. Pre-encode reconstruction retains its original CPU-only, no-history conditions.

For diagnosis, inspect staged versus requested outputs and actual publication. A warm leader can legitimately stage fewer files than a cold leader. Log messages identify the first replay or device conversion mismatch. Compare each result against a continuous solo run using the same renderer and conversion policy.

## What is shared

- For rates with the same picture as the first output, the normal movie pipeline retains its held pictures and render-ahead. Each encoder borrows the packed picture.
- With different pictures, sample and weave fields once, then crop once. Resize every output directly from that crop. A smaller first output can precede a larger one. An enlargement may reach twice the cropped width and height. A resize that shrinks one axis while enlarging the other ends the shared run. A matching size with a different active filter needs its own conversion.
- A distinct follower size and filter gets one set of packed planes, even when other rates intervene. Adjacent frames with the same known renderer key keep the packed inputs across batch boundaries. An unknown key requires fresh rendering unless the separate whole-picture proof below succeeds.
- For 8-bit pictures, followers at the leader's size can borrow its widened input planes immediately after a successful encode at the same frame index. Each distinct scaled picture widens once and retains the result through verified holds. Main10 uses its original samples. Geometry, plane length and depth must agree before a follower can consume the words.
- Each distinct bitrate recipe has one continuous AV1 encoder. Every fresh presentation tick advances every surviving encoder, including on a hold or keyframe. The first output encodes before its followers. Followers can run concurrently on existing Rayon workers. The owner accepts packets in queue order, verifies keyframe alignment and handles the original audio and WebM group boundaries.
- Quality-mode exports retain parallel closed groups. The exporter opens one encoder for the track description, then starts additional encoders only for uncached ranges. It retires them on replay. A cached target-bitrate stream still has to match in full. A quality-mode edit can combine cached and newly encoded groups.
- At each original mux boundary, verify one nonempty video block per tick with its expected timestamp, no video discard and a keyframe at the start of the movie. Mux boundaries can split a GOP. A failed range check abandons the private companions. Only a successful export, including the final cache source check, returns stages.
- Files that differ only in name, destination or audio borrow the first matching stream's video track and packets, even with intervening rates. Compare the active video settings before sharing. A rate or active resize change keeps its own history. The leader's interleaved group contributes only video to this step. Each file selects its own Opus blocks or silence, including any final trim.

- When the first output already has matching Opus, use its audio packets. Otherwise an adjacent run of identical active Opus settings shares its first follower's encoder, even across video rates. Match channel count, application and target bitrate on the common 48 kHz clock. A silent file or changed recipe ends that run. Different runs can encode concurrently. Only a prefix survives a failed write, so no copy can outlive its audio source.

Templates can retain settings for earlier formats. For WebM AV1, ignore the VP9 bitrate switch and generic quality field, the constant-quality value in bitrate mode, disabled crop and resize controls, and saved height when width determines the locked aspect. Use the same comparison for cached groups and live video. The GPU conversion check still applies to active resize changes. Publication checks the original unmodified module and destination.

The first report counts staged outputs, outputs reusing AV1 packets, frame indices with parallel follower dispatch, and additional scaled pictures packed. The last counter excludes the first output's resize and unscaled inputs. The follower Opus reuse counter counts each additional file written with a nonempty group from another follower, including work later discarded. Dispatch counts cannot establish simultaneous execution or speedup.

## Returning generated pictures

Matching sizes and active filters already share one pack across different rates. The remaining repeated work occurs across time. With a scaled follower, an A–B–A sequence used to draw A twice, resize it twice per distinct filter and pack it twice. The rate-only movie path has its own hold machinery.

The native queue tries to reuse complete packed inputs across intervening pictures by default. Set `EFFECTCRAFT_TESSERA_HOLDS=0` for the control. The feature switch takes precedence over `EFFECTCRAFT_TESSERA`. Standalone calls without a shared renderer choice still require the feature or global switch set to `1`. The scaled path reports `ladder source draws` and `certified ladder returns`. An ordinary adjacent hold bypasses both counters. A certified return can also cover an adjacent frame that had no ordinary renderer key.

The existing private-track proof compares generated CPU canvases at full resolution before output resizing. It requires a strict, progressive, uncropped RGB job with an 8-bit project and render, and no configured encoder helper. A Main10 encoder can widen those inputs. Examples of refusals include visual footage, a deep source, expression-dependent transforms, motion blur on a participating layer and unproven matte dependencies. A qualifying audio-only layer keeps its own clock. On a refusal the ordinary draw path remains available.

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

All files sharing a stream borrow the original packet storage through the last write in that group. Only distinct non-leader video histories reserve extra encoder and mux capacity. At UHD the existing estimate for one additional unchanged-size encoder is 316.4 MiB. With a 320 MiB cap even a second one can send the remaining files back through a full render. A failed stream ends the prefix at its first dependent file. Later copies of earlier streams retry in queue order.

Worker admission is nonblocking. A single worker, a refused grant or low packet headroom falls back to serial encoding. Parallel batches divide unused space in the 64 MiB follower video group before dispatch. An unexpectedly large packet can exceed its share. An encoder, packet, credit or write failure discards that stage and all later stages, including any speculative encoding. Those jobs may incur a second render. Audio, file buffers, codec internals and the first output have separate costs. Slow storage can delay cancellation.

## How to challenge a 10× claim

Compare the whole queue against both ordinary continuous exports and the prior ladder on identical inputs, hardware, thread counts and cache state. Include fallback, audio, final writes, publication and cleanup. Alternate run order. Record per-scene wall time, peak resident memory, footage requests, scaled picture counts, parallel dispatches, staged and published counts, worst regression and geometric mean. Separate cold and warm runs.

A separate unrun control uses twelve template-derived deliveries with zero spare encoder memory. Vary only inactive fields, then append an active bitrate or quantizer change and an identical tail. Require eleven staged and published copies, byte equality to each continuous solo output, and refusal before the changed recipe. Repeat on warm disk history and with a CLI helper configured. Inspect each queue receipt for group leader, staged or individual delivery. On a queue of twelve genuinely different rates, expect independent controllers even if the source is identical.

For constant quality, use one and four workers with moving image sequences. Require one source request per tick, preserved parallel GOP scheduling and eleven private copies before a mismatched quantizer. Repeat with retained history and compare cold, warm and edited runs to independent files. Move the edit between the first group, a middle group and the short tail. Measure encoder construction separately on warm hits. With a silent leader, switch audio channels and applications across runs of repeated settings and check the final partial Opus packet. These controls are authored and unrun.

For a single bitrate with twelve soundtracks, compare against the prior ladder and twelve serial exports separately. Count all retries. The most favorable case is a tight encoder budget with expensive matte and shutter rendering. A 10× improvement over twelve equal serial passes requires the eleven additional soundtracks and file deliveries to add less than 20% of one pass. First reproduce a silent copy of an audible leader, a distinct rate with two audio variants and a second copy of the leader. Require byte agreement with independent exports and compare the Opus tail. Repeat with one worker and zero spare follower mux bytes. The first new rate must stop the batch even if later files match the leader. These are unrun controls.

Twelve rates at one additional resolution can reduce twelve follower conversions to one per changing picture. The codec still processes twelve histories. If conversion were the only improvement, a 12× reduction in that stage would require at least 98.2% of the old wall time in that stage to reach 10× overall. Measure rendering, scaling, encoding and storage separately before attributing any win. In a conventional ladder with one rate per distinct size, conversion sharing alone saves nothing.

| Regime | Disproof or control |
| --- | --- |
| Demo, title, held cards | Count packs across holds and a hard cut. A stale picture or missing presentation tick fails. |
| Moving noise, footage, precomps | Compare one source pass and every output against its own continuous reference through several keyframes. Test the smallest output first. |
| Heavy effects, 4K | Compare a track matte with and without shutter blur, Screen, small adjustment layers, expression rigs and a plain draw. Include declined suffixes and memory pressure. |
| Odd sizes, 10-bit, matte | Cross both filters at one size. Compare full files and independently decoded planes, timing, colour and keyframes. |
| Audio | Mix silent, identical and distinct Opus recipes at fractional frame rates. Check end trim and interleave. |
| Failure controls | Exercise one worker, denied mux credits, Stop, short writes and destination collisions. Check cleanup and publication order. |
| Ineligible or unique sizes | Verify ordinary fallback beyond 2×, on mixed-axis shrink and growth, incompatible settings or unsupported paths. Include one output and a pair as overhead controls. |

For the enlargement case, compare twelve serial reconstructed exports against the same twelve outputs sharing a draw. Only expensive common rendering and reconstruction can plausibly yield a 10× total win. With equal serial costs, the added eleven encoders and writes must fit in 20% of a single pass. Measure the normal ladder with the same image sizes separately. A full-size AV1 encoder still processes every tick.

The enlarged moving-footage control uses an odd crop, Main10, a large first output, mixed filters and nonadjacent rates with a common width-only enlargement. It checks source requests, reconstruction count, independent files against solo exports, cancellation and a declined oversized suffix. The separate projection control exercises an HDR edge and fractional coverage. Neither control has run.

The moving-footage test uses a resized first output followed by twelve larger rates. The admission test interleaves filters under a memory limit that only accommodates the third follower if the first conversion is shared. Both compare standalone files. Neither test has been run on this change.

The [one-input, multiple-output examples in NVIDIA's transcoding guide](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/ffmpeg-with-nvidia-gpu/) illustrate separate encoders sharing an input. The [Rayon parallel iterator documentation](https://docs.rs/rayon/latest/rayon/iter/trait.ParallelIterator.html) describes the worker operations used here. Neither source supplies performance evidence for this exporter.


## Queue admission experiment

Compare twelve separate exports with the same twelve rates on one queue item, first with a cold disk cache and then with a warm cache and an edited source. Charge all preparation, probe renders, declined suffixes, audio, cache writes and publication. For twelve equal-cost exports, a twelvefold reduction confined to common work needs at least 98.2% of baseline time in that work to reach 10× overall. Reject a 10× claim above one tenth of matched end-to-end time. Report each regime independently, including one-output and unique-size controls.

The added source regressions cover cold, warm and edited histories with a copied prefix, an independent resized rate and a later copy. A six-frame nested composition uses an attached synthetic accelerator with CPU and GPU selection, a 16-bit render and both Main and Main10. An unrelated file becomes a hidden nested dependency in the permissive automation case. Reject byte differences, stale replay, a missing frame, changed device conversion, output publication out of order or any cache hit substituted for a new controller. These tests have not run. The synthetic accelerator cannot establish physical GPU parity or speed.
