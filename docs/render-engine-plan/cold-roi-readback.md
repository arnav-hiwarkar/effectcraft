# Cold export · sharing one RGBA32F readback

**MODELLED, unmeasured.** Cargo feature `effectcraft-gpu/roi-readback-plan` exposes
`roi_readback::plan_pair`. Default off. Neither build changes execution. Current
whole-export contribution is **0%**. No evidence yet of eligible pair frequency.

## Why this boundary

* [Apple tile memory](https://developer.apple.com/documentation/metal/tailor-your-apps-for-apple-gpus-and-tile-based-deferred-rendering)
  can keep intermediates local when compatible operations share a render pass.
  Combining wgpu submissions alone cannot establish that for compute kernels.
* [Command buffer guidance](https://developer.apple.com/library/archive/documentation/3DDrawing/Conceptual/MTLBestPracticesGuide/CommandBuffers.html)
  favours fewer submits while keeping the GPU busy. Two already-ready reads
  could share one submit and map. Waiting for another request risks starvation.
* [Metal video interop](https://developer.apple.com/videos/play/wwdc2019/608/)
  uses IOSurface to share physical backing. Unified memory alone proves neither
  format compatibility nor producer completion. Retain leases until consumption.
* [Core Image ROI](https://developer.apple.com/documentation/coreimage/ciimage/regionofinterest%28for%3Ain%3A%29)
  describes required source pixels. Pointwise reads can use corresponding bounds.
  Neighbourhood reads need proven halos and edge handling first.

Under `crates/render/src`, `pointwise.rs` handles compact CPU evaluation,
`accel.rs` accelerator routing, `auto.rs` measured backend choice and `passes.rs`
deferred retries. Under `crates/gpu/src`, `placement.rs` counts mixed stacks
including callbacks sharing a download, `deferred.rs` keys asynchronous results,
`command_budget.rs` bounds pending command buffers and `damage.rs` reuses a prior
canvas. `yuv.rs` and `yuv/lease.rs` cover sink transfers. Under `crates/export/src`,
`pipeline.rs`, `hardware.rs` and `reuse.rs` already handle crop, encoder selection
and compression reuse. See also `EVERYTHING.md` on pass batching and
`factory-mac/FINAL-PLAN.md` F2 on redundant analysis reads.

The gap is comparing **two distinct input footprints** against one padded map.
`fx_gen2.rs` already requests a single sample region via `context.rs`'s
`download_rect`. It does not establish an independent pair. Never join sequential
effects by texture address. A future caller must prove independent consumers,
a pinned immutable version, permitted readback and known input bounds. Count
each returned decline by variant and retain separate reads on any uncertainty.
No cross-frame reuse, global scheduling or change to shader arithmetic.

## MODELLED cost and decision

Use `readback.rs` Layout including its adapter and host caps. Require exact
rectangular union and a strict reduction in mapped bytes. Two adjacent 8×64
strips each map 256×64 bytes. Combined 16×64 maps 16,384 instead of 32,768
bytes, with unchanged 16,384-byte payload. A seventeenth column removes the
padding win. These are mapped spans, not measured bus traffic. Crop copies,
host memory peaks and lost overlap could erase savings.

After wiring, plausible **0–1% less cold wall time** if eligible non-overlapped
wait/map work takes 0–2% of first export start through final mux close and
half disappears net of splitting. This is a scenario, not a 5× prediction.

On Apple Silicon Mac and AnayPC, trace actual versioned pairs, decline counts,
map spans, submissions, waits, peak memory and encoder stalls. Compare ten
paired fresh-process exports per device with empty caches and identical
settings on analysis-heavy and no-pair controls. Check every pre-encode frame
byte and output order. Kill on any mismatch or eligible stalls below 0.5% of
wall time on both devices. Promote only with ≥0.5% median whole-export time
reduction on eligible workloads on both and ≤1% control regression.
