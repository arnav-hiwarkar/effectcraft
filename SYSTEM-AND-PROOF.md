# Export development snapshot

This branch combines work for evaluation. No build, throughput, quality or peak-memory result is available for the combination. The performance goals remain 10× for first exports, 50× for unchanged and revised exports, and half the peak resident memory. Measure all three separately.

## Running the development paths

Use the standard headless render command. Give the CLI a dedicated cache directory for persistent reuse. The disk cache has eviction and replacement policies. Keep source media and deliverables outside that directory.

```sh
effectcraft-cli render --project example.ecproj --comp Main --format h264 --disk-cache ./export-cache --out first.mp4 --json
effectcraft-cli render --project example.ecproj --comp Main --format h264 --disk-cache ./export-cache --out repeat.mp4 --json
```

Inspect `rendered[].timing.reused_frames` alongside the frame count and external elapsed time. A file in the cache does not guarantee a hit. A frame can be counted as reused before the muxer finishes, so only count successful exports. The optional `EFFECTCRAFT_SHORT_CACHE=1` experiment shortens the protection for reused layers in a single-output export. The normal policy remains active for shared and multi-output caches. A remembered eviction miss restores the longer protection. Earlier release can cost more when layers recur.

## Execution and correctness boundaries

1. The queue snapshots the project, settings and output modules. The guarded native worker signals completion to the CLI. Timeouts still permit progress updates. The final poll joins the worker and applies all outcomes, including delayed failures.
2. The export computes source-dependent frame keys for eligible persistent caches. Missing keys, unknown dependencies or failed entry validation require fresh work. The output path is independent of image identity. Video and audio have separate clocks. Audio is still mixed and muxed for a video cache hit.
3. Sequences and ProRes can reuse single images. Interframe formats reuse complete groups. The H.264 planner looks for actual cuts and preserves the longest complete match. Each renderer has a finite search budget. Exhaustion turns the remaining uncovered suffix into fresh work. Fixed intervals and independent images bypass this search budget.
4. Each new packet is borrowed from the mux path until the pending cache group admits it. The write path counts paired VP9 colour and alpha as one frame. Sequence payloads are copied after deduplication and byte reservation. On WebM replay, clusters take ownership of payloads in order. The next group cannot discard data still needed by a later batch of the current group.
5. Entry validation, cancellation, staging, encoder flush, track finalization and destination publication remain required. An unsuccessful export must not replace a usable previous file.

**Rate-control risk.** A keyframe can reset picture references while the previous frames still affect the bitrate controller. Even a collection of valid cache hits may come from different controller histories. Rate-controlled partial reuse needs quality, size, buffer, edit-list and seek evidence before adoption. Fixed-quality groups and independently coded frames have a narrower dependency problem. A timing review also identified a risk for a sole H.264 frame with B-frame delay. No claim of continuous-encode equivalence is made.

## What would establish a result

Use fresh processes and alternate baseline and candidate order on the same runner. Record the exact app, patch, resolved codec, hardware, input and output identities. Keep the cache empty for cold runs. Include cache setup, flush, close and publication in elapsed time. Compare each revision with a fresh export of the revised project. Record actual reused frames and input changes. Measure plain repeats, localized edits straddling a group boundary and audio-only edits separately.

Cover the intro, titles, cards, moving layers, nested grid, footage with audio, procedural noise, 3D, mattes, motion blur, moving and card scenes at 4K, partial alpha, high precision and odd dimensions. Publish per-scene paired medians, geometric mean and worst regression for both wall time and RSS. Preserve failed and refused rows. Exercise constrained memory, eviction, corrupted entries, disk full, slow sinks, cancellation and a killed worker.

Require independent native-depth decoding, exact frame and packet timelines, clean seeks including the last group, audio span and continuity, geometry, range, matrix, transfer, precision and alpha. When output changes, compare quality and size across a rate ladder as well as worst frames. No single-scene result establishes a general gain.

## Provenance

Development inputs include repeat-cache commit `6e7cde2c5`, CLI wake `560cac27c`, optional layer retention `1c0836b3a`, packet transfers `263495e74` and `bc6c254c3`, and bounded search `d80f18413`. The optional encoder patch is described in [the patch notes](patches/README-10wh.md). A normal checkout does not apply it automatically. No third-party encoder helper or new dependency is added by these changes.
