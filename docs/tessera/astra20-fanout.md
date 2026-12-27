# Streaming AV1 to MP4 and WebM

Experimental, native file export with software encoding. Off by default. No builds, timings, quality results or corpus measurements for this change.

## Hypothesis and rejection criteria

For one queue item whose deliveries use identical AV1 pictures, the MP4 sample writer can feed every WebM muxer from the same render and encode pass. WebMs with identical soundtracks share Opus encoding and cluster assembly even when other soundtracks intervene. Each delivery still pays for its file writes and publication. Reject on picture, metadata, timestamp or soundtrack divergence, incomplete delivery, queue order violations, unbounded retention or deadlock. Hold promotion until paired measurements include the entire queue through publication and cleanup.

## How to exercise it

Set `EFFECTCRAFT_AV1_FANOUT=1` in a native headless queue. Start with one AV1 MP4, then adjacent WebM modules using AV1. Choose fresh absolute paths in one folder. Use a strict render, Errors Only logging, unsplit modules, no attached accelerator, quota hook, overflow folders or external encoder. An attached disk cache is supported for the MP4 leader. WebM bitrate ladders still require live images and decline an attached disk cache. Leave Skip Existing and even-group rate control off. Keep video options identical. Try stereo AAC, mono Opus and silent WebM. The first report identifies the number of WebMs staged. The queue logs each actual publication separately.

The public Rust entry point `export_av1_fanout` returns the MP4 report and a prefix of privately staged WebMs. Each stage is consumed once at its own publication checkpoint. Run the unstaged suffix normally. A declined leader still runs through continuous export. The older `EFFECTCRAFT_FANOUT` path retains its own same-container history policy.

## Identical MP4 deliveries

With the same opt-in, place up to 15 adjacent AV1 MP4 copies after an AV1 MP4 leader in one strict native queue item. Use the same settings, including the soundtrack and all metadata controls. Only the module name and destination template can differ. A CPU batch without storage routing may interleave matching AV1 WebM companions and MP4 copies. A split module or incompatible output ends that run. The queue resumes at the first unstaged slot.

The MP4 copy path accepts an attached synchronous compositor in the native GUI. Deferred readback, active quota routing, external encoders, RGBA, project links, sinks and timeline staging are excluded. Use fresh absolute sibling paths and stable source files. With an attached quota hook, turn off storage overflow. The host still respects the queue's progress and cancellation barriers.

`export_av1_copies` uses one video stream, PCM mix, AAC encoder and mux. Every accepted write and backpatch goes to independent private files. Position queries need no follower seek. The output worker must finish and confirm the file length before a copy is eligible. A failed write retires that copy and its suffix. A failed leader yields no stages. Queue publication checks the destination, output module, original project and render settings again. Each file consumes disk space and writer capacity. No delivery reads back a published path or shares its inode.

## Data and failure boundaries

- Every WebM follows the samples accepted by the MP4 muxer in write order. A fresh encode, a validated cache hit and a quality-mode mix of fresh and cached groups all feed the same writer. A bitrate-controlled stream can replay only as a whole. Only the MP4 leader looks up and records video history. The original source checks still run before publication. Use stable inputs across the queue.
- A group holds at most 64 MiB of extra video payload shared across up to 15 WebMs. The final packet is borrowed. A refused mux credit or a packet that would exceed the cap triggers an early drain with the current packet borrowed too. The MP4 timing label counts early drains. Additional WebM clusters change file bytes and add headers. Compare demuxed payloads, timestamps, key flags and trim under pressure.
- Mix through the original group boundary once. Emit audio before the next video timestamp and keep equal-time audio for that video block. Split groups retain at most 256 KiB of encoded audio and descriptors per distinct soundtrack between calls. A larger backlog drops that soundtrack’s first slot and all subsequent slots. Transient audio mixing, encoder state and the render window have separate costs.
- Tracks in the batch share the cluster layout and Opus timeline when they are silent or have the same active channel count, bitrate and application. Saved PCM rate and format do not change Opus. Each file retains a validated header, segment size patch, private journal and publication step. A short first write forwards exactly the accepted prefix. AAC keeps its own edit, sample rate and flush.
- Set `EFFECTCRAFT_ASYNC_IO=1` for bounded native movie writers. Each admitted file has three 256 KiB buffers and a dedicated thread. If startup or the write reservation fails, that file stays synchronous. A full queue can still delay encoding and Stop. No encoder worker waits on another task in the same pool for file progress.
- Invalid samples, a count mismatch or a failed MP4 cannot publish incomplete stages. A follower setup, group, write or trailer failure retains only the successful prefix. The failed slot and later slots use ordinary export if the queue reaches them. Stop or a late collision preserves earlier deliveries and drops pending stages. Simultaneous private files can exhaust storage sooner than serial delivery.

## Cost model and disproof plan

Let V be a shared video pass, D the average per-output audio, mux and write cost, B the extra buffering and scheduling cost, and N the number of outputs. With different soundtracks and equivalent cold passes the illustrative ratio is N(V + D) / (V + ND + B). A pair is bounded by 2× in this model. Even with 16 deliveries, 10× requires V at least 24D plus 10B/6. Warm layers, existing packet reuse and output contention can reduce the gain. This model predicts no single-output improvement.

| Regime | Prediction to challenge |
| --- | --- |
| Demo, title, cards | Holds and warm layers reduce avoidable drawing. Measure encode share separately. |
| Moving, footage | Count source requests and compare the complete decoded timeline. A follower should require no extra video reads. |
| Heavy effects, 4K | Potentially high avoided work. Watch peak memory, mux credit refusal, group size and disk pressure. |
| Alpha | An identical alpha-only matte can share. RGBA and VP9 alpha take ordinary export. |
| 10-bit, odd sizes | Match the profile and crop exactly. Compare deep Main10 odd output with standalone delivery, including colour and timing. |
| Other codecs, WebM first, mismatched or split outputs | Ordinary queue control. Verify no shared receipt. |

Separate the following comparisons before aggregating results.

1. Compare cold standalone passes against one shared export with ample mux headroom. Verify byte parity with the same encoder options and worker count.
2. Force zero spare mux credits. Compare one MP4 plus eleven WebMs through publication with independent delivery. Count source reads, mux refusals, extra clusters, and actual staged and published files. This is a stress case.
3. Seed only the MP4 cache. Request new WebMs on a whole hit and after an edit to a middle quality-mode group. Check that audio is still live, the leader reports the expected reused frames, and a cancelled replay leaves no staged file.
4. Hold video sharing constant. Compare one and twelve matching WebMs, then change the Opus bitrate between copies. Count source audio requests and check each result against its independent recipe. The opportunity to remove repeated audio work is largest when mixing dominates.
5. Compare twelve equal MP4 modules with the same queue running serially, with and without an attached native compositor. Repeat with active overflow, a changed AAC sample rate, an occupied path and Stop at a follower. Check independent bytes after editing a published file. If the serial queue takes twelve equal passes, a 10× result requires all extra writes, scheduling and publication to fit below 20% of a single pass. Measure a warm serial baseline separately.

The new controls are unrun. Independent decoding, constrained-disk trials and per-scene measurements remain open. Report elapsed time through publication, peak memory, geometric mean and worst regression for each regime. A reduction in encode or mix count alone cannot establish a wall-time speedup.


## H.264 and HEVC mirrors

Set `EFFECTCRAFT_MP4_FANOUT=1` for identical H.264 or HEVC modules in the same strict native queue item. The same 15-follower limit and fresh sibling path requirements apply. The first module negotiates automatic hardware selection and handles any permitted software fallback. Explicit hardware exporters, independent rate groups, fragmented MP4 and HEVC VFR stay on their ordinary paths. Rate-controlled cache hits require a whole history. The copies receive every mux write, including the AAC tail and final index patches.

The Rust entry point `export_mp4_copies` accepts H.264, HEVC or AV1. Use `publish_for` at each original queue slot. Keep source files and providers stable through the batch. A stage shares the leader's encoding cost. Measure wall time from the first export through the last publication, including cleanup.

For a paired trial, alternate three fresh output paths with the switch off and on. Match settings, disk cache state, encoder choice and machine load. Repeat with twelve paths, with silence and with 44.1 kHz audio ending between frame boundaries. Compare full files against the leader, plus independently decoded video, PTS and audio against standalone export. Include an occupied middle path and an incompatible audio slot. Reject any stale or incomplete delivery. Keep the feature opt-in until three outputs improve by at least 1.3× while peak memory stays within 1.5× a single export.

## Mixed MP4 and WebM setup under pressure

Hypothesis recorded before implementation at `457d853f9`. The queue can publish only a contiguous prefix. Opening all MP4 mirrors first and WebMs separately can still spend file handles, worker buffers, disk writes and Opus reads on outputs beyond a known setup failure. Opening both kinds in queue order should avoid that work and give earlier slots first access to scarce writer credits.

Disprove it by occupying a middle destination after planning. Use a silent MP4 leader, a silent WebM, a blocked MP4 and an audible WebM. Compare source audio reads with the silent prefix alone and with a successful audible delivery. Reject if the blocked run reads audio for the suffix, loses the earlier WebM, changes its bytes, replaces the occupied path, leaks a private file or stalls with one worker. Reverse the container order and inspect file creation and write credits. Repeat with async writes and zero spare mux credits. Check a healthy interleaved batch against standalone deliveries for the scene and format matrix above. No throughput or memory result is assumed.

The MP4 mux now requests all follower files in one pass before writing its header. A failed open or synchronous WebM header error ends setup across both containers. Header failure closes the writer before removing its private file. This adds no worker, lock or channel. A failure discovered later during writing or finalization can still cost work in the other container until the final prefix is assembled. A stalled device can still block a write or worker join.

The new one-worker regression compares source reads and first WebM bytes across a silent prefix, a complete batch and a blocked mirror. It is unrun. No build, deadlock trial, output comparison or performance measurement was performed for this change.
