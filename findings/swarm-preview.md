# Swarm preview/memory/GPU-ROI/camera-once (flag-off)

Base: fork `10wh/all` a9b99e32. Drafts #371 (epoch cancel), #373
(governor), #370 (GPU HDR) are siblings, not duplicated here.
Upstream read-only: storytold/effectcraft #5764 preview-cache reorder,
#5150 stale preview release, #4135 GPU ROI, #4180 camera-once.
Ideas reimplemented; no upstream code copied. Audit:
`factory-next/AUDIT-4301-VS-OURS.md` (upstream better on these four).

## Switch

Everything off unless `EFFECTCRAFT_SWARM_PREVIEW=1`. Customizable
counters/receipts (see `crates/project/src/swarm_preview.rs`):

- `..._STALE_GRACE_MS` (3000), `..._SCAN_MS` (1000)
- `..._ROI_MIN_SAVING_PERMILLE` (0..1000)
- `..._CAMERA_MEMO_ENTRIES` (8, 0 = memo off)
- `..._RECEIPT=off|kv|json`, `..._RECEIPT_FIELDS=a,b,c` (stable names,
  unknown ignored, order honoured)

## Slices

1. Preview reorder (`project/comp.rs`, `project/dirty.rs`): a reorder
   dirties only windows where the ordered active set differs; expression
   layers (index-seeded, judged on the unfiltered comp) and
   other-times-effect layers are reached whole; environment/solo/settings
   still invalidate everything. Counters: kept/dirty windows,
   full invalidations avoided.
2. Memory stale series (`ui-egui/frames.rs`): on viewer passes
   (`retain_panes`, throttled), series nobody shows/requests/renders and
   untouched past grace leave RAM (CPU+GPU); playhead, pane-waited and
   inflight contents protected; keepers snapshot drops with its last
   frame. Disk copies stay. Counters: released/kept series, bytes.
3. GPU ROI (`gpu/walk.rs`): existing conservative ROI canvas gains
   economics — decline to CPU when saving < configured permille.
   Counters: accepted/declined, pixels saved. Layer culling/effect-stack
   cropping from #4135 not ported (needs physical-GPU parity proof).
4. Camera-once (`render/three_d/camera.rs`): bounded per-thread memo
   keyed on project/comp/camera-layer addresses + comp id + time + expr
   host; overrides/no-expr bypass. Counters: hits/misses/evictions.

## Evidence / limits

Labels: **unmeasured**. No speed/RSS claim; counters exist for
Mac/AnayPC measurement. Kill criterion: any frame differing from
flag-off, or a counter firing outside its guard. Known limits:
stale release only scans on viewer passes; camera memo trusts snapshot
address identity (edit replaces Arc → miss; in-place mutation of a live
snapshot would be a wrong hit — flag-off until proven); ROI decline
falls back to today's CPU path, never to a wrong frame.

## Neon pipeline incorporated (research-final/gemini-neon-pipeline.md)

Modelled, not measured: bounded-credit stage DAG, never drop/block the
offline path, audio paces the video frontier, zero-copy residency
(3-layer 4K60 HDR copy 10.03 GB/s vs 0.053 GB/s zero-copy, ~189x
modelled), fused convert, memory governor L0-L4, P0 = DAG + bounded
queues + residency + pools + fused convert. Applied here:
stale release is bounded-credit (`..._STALE_MAX_PER_SCAN`, oldest
first, excess counted as `stale_series_deferred`, never a viewer-pass
stall); playhead/inflight series are protected (frontier/offline never
dropped); GPU ROI decline is residency economics (a low-saving ROI
does not pay its setup/copy); camera memo is a bounded pool. Async-IO /
front-moov / encoder-pool items belong to export lanes, not this one.

## Neon micro incorporated (research-final/gemini-neon-micro.md)

Modelled: unfused RGBA32F CPU 426 B/px / 47 ms DRAM floor at 4K vs
18 B/px / 1.99 ms with L2 tiling+fusion. Applied here: dirty-interval
culling is the reorder window comparison, now allocation-free
(iterator equality, no per-window `Vec`); stale scans reuse a pooled
scratch slab (`Cache::swarm_scratch`) instead of allocating per scan;
camera memo is a bounded pool. Zero-copy P010, pyramid blur, RGBA16F
storage, SIMD FTZ/DAZ, tetrahedral LUT, macro-tile rayon and GPU
register pressure belong to render/GPU lanes, not this one.

## Neon preview incorporated (research-final/gemini-neon-preview.md)

Modelled: EditGen+SeekEpoch freshness, audio-clock master, mailbox
latency-1 (scrub 28.7 ms @60 Hz modelled), proxy AssetId switch
<=1 frame with export locked to originals, fused scopes <=0.5 ms,
demand DAG with Merkle dirty intervals, JIT crossover at 0.75 frame
budget, 3-tier cache, temporal-radius ring, exact seek both ways
(p95 4K G60 HW 148 ms modelled). Applied here: reorder dirty windows
are the demand-DAG dirty interval (kept windows are the Merkle-clean
subtrees); stale release is the 3-tier cache demotion RAM -> disk ->
re-render, with the playhead (audio-paced frontier) and inflight work
protected as the temporal ring; bounded per-scan credit is the
mailbox (latest work wins, excess deferred+counted, never queued
unboundedly); counters/receipts carry the EditGen/SeekEpoch-style
evidence (kept vs dirty windows, released vs deferred series) so seek/
scrub p95 can be measured, not asserted. Proxy switching, fused
scopes, thumbnail atlas and HW seek belong to viewer/media lanes.
