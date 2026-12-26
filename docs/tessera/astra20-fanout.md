# Streaming AV1 to MP4 and WebM

Native file export with software encoding tries eligible adjacent modules by default. No builds, timings, quality results or corpus measurements for this change.

## Hypothesis and rejection criteria

For one queue item whose deliveries use identical AV1 pictures, the MP4 sample writer can feed every WebM muxer from the same render and encode pass. Adjacent WebMs with identical soundtracks also share Opus encoding and cluster assembly. Each delivery still pays for its file writes and publication. Reject on picture, metadata, timestamp or soundtrack divergence, incomplete delivery, queue order violations, unbounded retention or deadlock. Include the entire queue through publication and cleanup in paired measurements.

## How to exercise it

Use a native queue. Set `EFFECTCRAFT_AV1_FANOUT=0` for a serial control. Start with one AV1 MP4, then adjacent WebM modules using AV1. Choose fresh absolute paths in one folder. Use a strict render, Errors Only logging, unsplit modules, no deferred accelerator, active storage quota routing or external encoder. A synchronous compositor can supply the final encoded packets. An attached disk cache is supported for the MP4 leader. A WebM bitrate ladder needs live pictures for additional rates. A complete cache replay can feed only identical video recipes. Leave Skip Existing and even-group rate control off. Keep video options identical. Try stereo AAC, mono Opus and silent WebM. The first report identifies the number of WebMs staged. The queue logs each actual publication separately.

The public Rust entry point `export_av1_fanout` returns the MP4 report and a prefix of privately staged WebMs. Each stage is consumed once at its own publication checkpoint. Run the unstaged suffix normally. A declined leader still runs through continuous export. The older `EFFECTCRAFT_FANOUT` path retains its own same-container history policy.

## Identical MP4 deliveries

Place up to 15 adjacent copies after an H.264, HEVC or AV1 MP4 leader in one strict native queue item. Set `EFFECTCRAFT_MP4_COPIES=0` to disable mirroring for all three codecs. The AV1 switch also disables AV1 copies. Use the same settings, including the soundtrack and all metadata controls. Only the module name and destination template can differ. The first follower selects either MP4 copies or, for AV1, WebM companions. A different container, a split module or an edited output ends that run. The queue resumes at the first unstaged slot.

The automation command allows missing footage by default. Such a queue needs the same [generated media proof](av1-ladder.md#native-caller-audit) as a WebM ladder before MP4 outputs can share the live movie. Any reachable file, including audio, requires a strict queue. The proof never changes missing-media policy.

The MP4 copy path accepts an attached synchronous compositor in the native GUI. Deferred readback, active quota routing, external encoders, RGBA, project links, sinks and timeline staging are excluded. Use fresh absolute sibling paths and stable source files. With an attached quota hook, turn off storage overflow. The host still respects the queue's progress and cancellation barriers. Even-group rate control, explicit HEVC variable frame duration and continuous spill with a cache retain their own export paths.

`export_mp4_copies` uses one video stream, PCM mix, AAC encoder and mux. Every accepted write and backpatch goes to independent private files. Position queries need no follower seek. The output worker must finish and confirm the file length before a copy is eligible. A failed write retires that copy and its suffix. A failed leader yields no stages. Stage publication checks the destination and output module again. Each file consumes disk space and writer capacity. No delivery reads back a published path or shares its inode.

## Data and failure boundaries

- Every WebM follows the samples accepted by the MP4 muxer in write order. A fresh encode, a validated cache hit and a quality-mode mix of fresh and cached groups all feed the same writer. A bitrate-controlled stream can replay only as a whole. Only the MP4 leader looks up and records video history. The original source checks still run before publication. Use stable inputs across the queue.
- A group holds at most 64 MiB of extra video payload shared across up to 15 WebMs. The final packet is borrowed. A refused mux credit or a packet that would exceed the cap triggers an early drain with the current packet borrowed too. The MP4 timing label counts early drains. Additional WebM clusters change file bytes and add headers. Compare demuxed payloads, timestamps, key flags and trim under pressure.
- Mix through the original group boundary once. Emit audio before the next video timestamp and keep equal-time audio for that video block. Split groups retain at most 256 KiB of encoded audio and descriptors per distinct adjacent run between calls. A larger backlog abandons that run and its suffix. Transient audio mixing, encoder state and the render window have separate costs.
- Adjacent tracks share the cluster layout and Opus timeline when they are silent or have the same active channel count, bitrate and application. Saved PCM rate and format do not change Opus. Each file retains a validated header, segment size patch, private journal and publication step. A short first write forwards exactly the accepted prefix. AAC keeps its own edit, sample rate and flush.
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
| Mixed video codecs, VP9 WebM, mismatched or split outputs | Ordinary queue control. Verify no shared receipt. |

Separate the following comparisons before aggregating results.

1. Compare cold standalone passes against one shared export with ample mux headroom. Verify byte parity with the same encoder options and worker count.
2. Force zero spare mux credits. Compare one MP4 plus eleven WebMs through publication with independent delivery. Count source reads, mux refusals, extra clusters, and actual staged and published files. This is a stress case.
3. Seed only the MP4 cache. Request new WebMs on a whole hit and after an edit to a middle quality-mode group. Check that audio is still live, the leader reports the expected reused frames, and a cancelled replay leaves no staged file.
4. Hold video sharing constant. Compare one and twelve matching WebMs, then change the Opus bitrate between copies. Count source audio requests and check each result against its independent recipe. The opportunity to remove repeated audio work is largest when mixing dominates.
5. Compare twelve equal MP4 modules with the same queue running serially, with and without an attached native compositor. Repeat with active overflow, a changed AAC sample rate, an occupied path and Stop at a follower. Check independent bytes after editing a published file. If the serial queue takes twelve equal passes, a 10× result requires all extra writes, scheduling and publication to fit below 20% of a single pass. Measure a warm serial baseline separately.

The new controls are unrun. Independent decoding, constrained-disk trials and per-scene measurements remain open. Report elapsed time through publication, peak memory, geometric mean and worst regression for each regime. A reduction in encode or mix count alone cannot establish a wall-time speedup.
