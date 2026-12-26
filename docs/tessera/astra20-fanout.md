# Streaming AV1 to MP4 and WebM

Experimental, native software only. Off by default. No builds, timings, quality results or corpus measurements for this change.

## Hypothesis and rejection criteria

For one queue item whose deliveries use identical AV1 pictures, the MP4 sample writer can feed every WebM muxer from the same render and encode pass. Each delivery still pays for its audio, container and storage. Reject on picture, metadata, timestamp or soundtrack divergence, incomplete delivery, queue order violations, unbounded retention or deadlock. Hold promotion until paired measurements include the entire queue through publication and cleanup.

## How to exercise it

Set `EFFECTCRAFT_AV1_FANOUT=1` in a native headless queue. Start with one AV1 MP4, then adjacent WebM modules using AV1. Choose fresh absolute paths in one folder. Use a strict render, Errors Only logging, unsplit modules, no attached accelerator, quota hook, overflow folders, disk cache or external encoder. Leave Skip Existing and even-group rate control off. Keep video options identical. Try stereo AAC, mono Opus and silent WebM. The first report identifies the number of WebMs staged. The queue logs each actual publication separately.

The public Rust entry point `export_av1_fanout` returns the MP4 report and a prefix of privately staged WebMs. Each stage is consumed once at its own publication checkpoint. Run the unstaged suffix normally. A declined leader still runs through continuous export. The older `EFFECTCRAFT_FANOUT` path retains its own same-container history policy.

## Data and failure boundaries

- Read the software encoder's AV1 configuration and take packets after successful MP4 sample writes, in mux order. No per-follower encoder, replay cache, published-file read or second footage pass. The opt-in shares the leader's live pictures even if a source changes later. Use stable media for comparisons.
- Keep one shared copy of each packet for the current WebM cluster group. Drain all active writers synchronously before accepting another group. Keep at most 15 followers and 64 MiB of additional video payload per group. The existing render window, native writer buffers, per-track encoder state and audio are separate. Stage credits, when enabled, can refuse a packet immediately. No worker waits for another fanout worker to consume a queue.
- WebM uses its normal track headers, millisecond clock, cluster splitting and tail patch. Each WebM has its own Opus encoder, channel mix, cursor, delay and discard padding. AAC keeps its MP4 edit, sample rate and flush. The leader's wall time includes staging. Its sample write time includes companion mux and audio work. A shared frame is never a disk hit.
- Missing configuration, unsafe packets, a count mismatch or pressure prevent delivery of incomplete stages. A follower setup, group or trailer failure retains only the successful prefix. The failed slot and all later slots run through ordinary export if the queue reaches them. A failed MP4 returns no stages. Stop or a late collision at WebM publication preserves earlier deliveries and drops pending stages.
- Slow synchronous storage delays the leader and can delay Stop. Simultaneous private files consume space before the first commit. A full volume can fail the leader earlier than serial delivery. File cleanup during unwinding is best effort. Exercise these cases on the intended filesystem before promotion.

## Cost model and disproof plan

Let V be a shared video pass, D the average per-output audio, mux and write cost, B the extra buffering and scheduling cost, and N the number of outputs. For equivalent cold passes the illustrative ratio is N(V + D) / (V + ND + B). A pair is bounded by 2× in this model. Even with 16 deliveries, 10× requires V at least 24D plus 10B/6. Warm layers, existing packet reuse and output contention can reduce the gain. This model predicts no single-output improvement.

| Regime | Prediction to challenge |
| --- | --- |
| Demo, title, cards | Holds and warm layers reduce avoidable drawing. Measure encode share separately. |
| Moving, footage | Count source requests and compare the complete decoded timeline. A follower should require no extra video reads. |
| Heavy effects, 4K | Potentially high avoided work. Watch peak memory, mux credit refusal, group size and disk pressure. |
| Alpha | An identical alpha-only matte can share. RGBA and VP9 alpha take ordinary export. |
| 10-bit, odd sizes | Match the profile and crop exactly. Compare deep Main10 odd output with standalone delivery, including colour and timing. |
| Other codecs, WebM first, mismatched or split outputs | Ordinary queue control. Verify no shared receipt. |

The added tests compare standalone file bytes at fractional frame rate with different audio policies, count movie-footage requests, reject an invalid Opus track and mismatched depth, and exercise one-worker cancellation, late collisions and abandoned stages. They have not run. Further gates include independent decoding, constrained disk and short-write injection, Stop during queue publication, and paired single, two, three and many-output trials with per-scene wall time, geomean, worst regression, peak memory and actual staged versus published counts.
