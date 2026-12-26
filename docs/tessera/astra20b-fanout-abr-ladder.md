# One-pass AV1 WebM ladder

Set `EFFECTCRAFT_AV1_LADDER=1` for a native CPU Render Queue item. Put an unresized, bitrate-controlled AV1 WebM first. Add adjacent AV1 WebM modules with their own target rates, optional downscales and audio. For example, use a 3840×2160 source at 12,000 kbps with 1920×1080 at 5,000 kbps and 1280×720 at 2,500 kbps. Those are example settings. One-pass rate control may miss a target. Each file is a standalone rendition. Packaging, manifests and segment delivery remain separate.

The Rust API is `effectcraft_export::export_av1_ladder`. It returns the leader report and a private prefix of stages. Publish each stage on its own queue turn and export the remaining suffix normally. The existing [MP4 packet sharing path](astra20-fanout.md) still uses `EFFECTCRAFT_AV1_FANOUT=1` and requires identical video. Neither flag enables the other.

## Admission and boundaries

- The item, time span, frame rate, crop, channels, depth, key interval and other video options must agree. Use RGB or an alpha-only matte, bitrate mode at 50 kbps or more, unsplit modules, strict footage and Errors Only logging. Use fresh absolute names in the same folder. Skip Existing, overflow destinations, storage hooks, disk histories, external encoders, attached accelerators and even-group mode fall back to regular export.
- The common picture is sampled once at the render depth. Same-size rungs borrow the leader's converted pixels. A ladder with only rate changes keeps normal held pictures and render-ahead. For scaling, retain a single cropped source and resize each rendition directly from it with the ordinary bilinear or bicubic path. This serializes the scaled path. Source files should stay stable throughout the queue.
- Keep a continuous encoder per rung, with its own reference pictures, rate history, codec configuration and Opus state. Verify each immediate packet against the leader's frame index, key flag and zero offset. Use the same cluster clock and independently drain audio and patch each trailer. Leader time includes companion work. The encoder receipt counts private stages. The queue reports publication separately.
- Up to 15 followers can be admitted. Estimate each padded encoder working set and resize scratch against 320 MiB or one quarter of known free memory, whichever is lower. Limit retained companion video payload to 64 MiB per group. Stage credits, when enabled, can refuse immediately. These are admission estimates. Codec internals, audio, the leader and filesystem buffers contribute to actual memory.
- The first refused packet or failed write drops that stage and all later stages. The producer never waits for a credit or for another worker to drain a branch. Slow synchronous storage can still delay Stop. Temporary files consume space on the destination volume and may make the leader fail sooner. A cancelled or failed leader hands out no stages. A late destination collision must preserve the arriving file.

## How to falsify the win

Run `cargo test -p effectcraft-export --lib --test it -- av1_fanout av1_ladder webm_av1::fanout a_refused_opus_track` and `cargo test -p effectcraft-engine --lib -- render_queue::fanout`. Compare every delivered file with a fresh export using the same output settings and worker count. Changing the rate on moving, textured input must change the stream. For the pressure test one worker holds the entire mux budget after a group drains, releasing it only when export returns. Waiting on that permit would deadlock.

For N outputs, let D be the draw cost per pass and E the sum of independent resize, encode, audio and write costs. With extra overhead B and no overlap, the modeled ratio is (N × D + E) / (D + E + B). A two- or three-rung job cannot reach 10× under this model. At 16 outputs that would require 6D ≥ 9E + 10B. Compare entire queues to account for overlap and existing caches.

| Regime | Counterexample to seek |
| --- | --- |
| Demo, title, cards | Cheap holds can make scaled serial processing slower. Compare rate-only and scaled ladders. |
| Moving, footage | Count actual video reads and verify the whole timeline across keyframes. |
| Heavy effects, 4K | Record peak memory, refusals, staged count and wall time through the final publication. |
| Alpha, 10-bit, odd geometry | Compare matte-only and RGB with odd crops, both resize modes, fractional clocks and different Opus policies. RGBA must decline. |
| Single output, quality mode, changed cadence or depth | Expect ordinary independent exports from the first incompatible slot. |

No wall-time or quality gain has been measured for this lane.
