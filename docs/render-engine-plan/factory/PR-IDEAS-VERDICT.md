# PR ideas verdict — whole render engine (2026-12-28)

Terra unavailable in Codex CLI; 3 Astra 6.3 medium checkers in Terra role (pr-check-1/2/3.md), ideas/designs only, code rewritten in new engine. Sweeps: 710 open upstream PRs, 57+35 idea-relevant deep-read.

## Ranked take-list (all 3 checkers agree on order)
1. **Proof first** (#5807 harness, #4303 counters): replay 7/15 wrong-frame edits in shadow mode vs fresh renders; count evals/pixels/copies/transfers/peak bytes/time-to-first-changed-pixel. Any false hit blocks reuse.
2. **Share evaluated dependencies before surfaces** (#4180 camera/property memo 3→24fps claim, #5321 source-read CSE, #3339 precomp memo, #1466 expression validated reuse, #5764 changed-spans): per-snapshot memo for camera/light/masks/text/shapes/expressions; edit-impact narrowing, never hit authorization.
3. **One memory governor, reserve before dispatch** (#4310/#4312 all stores incl plugin/GOP/sampleImage/roto, #4407 Windows commit, #5737 Linux pressure, #5150 preview live-set leases, fork F6/F65/F67/F79 accounting): reject fixed caps (#5160 1/16, fork F45 batch-6); admission by predicted live bytes.
4. **Demand scheduling** (#5397 visible > idle, #4103 helper async, #5386/F75 draft-on-drag): coalesce identical requests pre-dispatch, cancel stale after last consumer, fair progress for export.
5. **Spatial/temporal demand as node contract** (#4135 GPU ROI+culling, #5409 blur ∝ layer, #4879/#4878 painted bounds, #5439 stream shutter samples, #2012 adjustment ROI correctness, fork F72 opaque cover): ROI/bounds in graph contract, not five hacks; hidden-skip gate ≥10% + parity.
6. **Backend placement by transfer evidence** (#4876 trace, #5158 skip GPU stack, #5407 binding limits, #5338 bound 3D/particles, #5739 GPU OOM retry, #4811 zero-copy pack, #4235 Classic3D GPU): GPU session never dies from one frame; attempt/decline/fallback primitive.
7. **Copy elimination + CoW** (#4308 in-place unique buffers, #4309 WASM in-place, fork copy cluster): buffers move/CoW, effects declare in-place; published CAS immutable.
8. **WASM, gated** (#4119 wasmtime JIT+SIMD+multi-core adapt-down: profile visible first, cold-JIT/determinism gates; #4306 pure-prefix skip only proven stateless; #1996 time in key; #3790/#3664 helper concurrency adapt).
9. **Fidelity contract to nodes** (#4807 purpose/draft, #3577 native uploads/resident mattes, #3576 temporal sharing): draft never satisfies final; key observable differences only.
10. **Reuse differentiators, held** (fork #177/#178 moved/blur reuse, #183 HW calibration ranges, #4239 trim-moved): adapt-hold until identity fuzz + shadow proof; Auto HW off uncalibrated.

## Reject / ignore
#5160 fixed 1/16 cap, #3740 parallel exchange-file copy, #5323 parallel hash scans (pass content ID), fork F45 fixed batch, F73 allocator tuning, #4880 branchless premultiply (kernel profiling), #2258 WebP (codec sink), CI/UI/import PRs.

## Coverage gap
Sweeps thin on text/shape/color: separate shaping→geometry→raster→mask→paint; paint-only edit preserves shaping; display-transform edit preserves scene-linear pixels. Needs its own researcher lane.

## Design contract (consensus)
Immutable snapshot request (time/region/quality) → versioned recipe + ordered input digests + observable context (color/precision/alpha/seed/purpose/backend-if-observable) → immutable CAS result. Unknown reads = recompute; unknown support = full input; residency/priority outside identity.
