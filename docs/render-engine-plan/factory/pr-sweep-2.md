# PR sweep 2 — open PR ideas to steal for a new engine (2026-12-28)

Scope: `gh` read-only. Upstream open list sampled 300 (keyword-filtered), fork 85 open; 35 PRs deep-read (body/stats/checks/reviews). Ideas/designs only — code will be rewritten. Quality = checks/reviews/measured evidence in PR body, not code review.

## Tier 1 — steal the idea, design around it

| PR | Idea | Quality signal | Risk / note |
|---|---|---|---|
| storytold#4119 (draft) | wasmtime Cranelift JIT + SIMD, deterministic NaN, fuel, multi-core tiled `ec_render_rows` | +891, 2 reviews, licence/MSRV addressed | JIT compile latency, determinism across machines, sandbox limits; biggest WASM lever |
| storytold#4135 | Native GPU ROI compositing + 2D layer culling + effect-stack ROI cropping | 11 checks ok, +675 | Stencil/wireframe edge cases; ROI must be in graph contract, not viewer hack |
| storytold#4180 | Eval memo: expression camera/light worked out once per frame (3→24fps claimed) | 15 reviews, +1476 | Generalise: per-snapshot memo for all property/expression eval, not camera-only |
| storytold#3339 | Per-frame precomp memo, inherited, keyed by comp/time/scale/project/inherited switches, lock never held across render | 5 reviews, checks ok | Only intra-frame; new engine: single-flight CAS node, same key discipline |
| storytold#4303/#4306/#4307/#4308/#4309/#4310/#4312 (draft stack) | S0 counters, content keys, precomp cache+in-flight wait, plugin-call skip + effect-prefix cache, cost/byte eviction (GreedyDual), CoW in-place buffers, WASM in-place memory, every store under one accountant (instances/results/GOP/GIF/sampleImage/roto) | No checks/reviews, stacked, speed claim retracted | Take designs, never transplant; plugin skip only pure API-1/no-host/no-other-time calls |
| storytold#5150 | Preview live-set: unused series frames leave RAM after 3s, disk-cache return (2.1→0.03GiB after undo) | 9 reviews, 11 checks, measured | Grace period tuning; generalise to all sinks |
| storytold#5764 | Reorder keeps cached frames it can't change: changed-spans via ordered active-layer windows | 5 reviews, checks ok | Template for edit-impact analysis / early cutoff |
| storytold#5409 | Motion blur cost ∝ layer size not comp (480 layers: 39% instructions CPU, 5% pixels GPU) | checks ok, measured | ROI/bounds discipline everywhere |
| fork#177/#178 (held drafts) | Frame key excludes moved times; shutter-reach key for motion blur — reuse after ripple/edit elsewhere | No checks/reviews | Correctness: protected regions, other-time effects, nested blur, 3D; needs identity fuzz |
| fork#183 (held draft) | HW calibration range key: bitrate/length ranges (≤2×/≤4× spacing, ≥3 lengths, all pass) | No checks | Only inside tested ranges; Auto HW stays off uncalibrated |

## Tier 2 — strong supporting ideas

- **Memory governor pieces:** storytold#5160 export layer cache cap 1/16 RAM (measured 4K); #5737 caches yield in ~250ms under Linux RAM pressure (OOM kills inferred, not reproduced); #5158 skip GPU stack when first effect CPU (~80ms/4K frame, identical pixels); #5739 GPU OOM as per-frame attempt, retry GPU not permanent CPU fallback (11s vs 25s); fork#6 shared `Budgeted` interface; fork#45 batch cap 6 (memory −19–39%, time +3.5–7.9% — fails own bar, idea only: admission by bytes).
- **Preview/scheduler:** storytold#5397 priority queue (visible viewer > idle caching); #5386 draft during any property drag; fork#75 timeline drags → adaptive resolution; storytold#5745 render thread limit live-adjustable (user control, not speed).
- **Copy elimination pattern:** fork#1/#13/#20/#24/#26/#28/#30/#31/#32/#33/#34/#35/#37/#38/#51 — in-place keying/effects, no full-frame copies. New engine rule: buffers move/CoW, effects declare in-place.
- **Key hashing:** fork#43/#44/#54/#66 — hash values not Debug-format (sim keys 3.7–5.1× synthetic); fork#47 disk-cache hit no payload copy (small measured).
- **GPU correctness bounds:** storytold#5407 binding-size check (don't kill GPU session); #5338 bound overlap/particle work, decline to CPU; #5321 read source layer once per mode (CSE in GPU walk); fork#74 software adapter → CPU export (llvmpipe demo 9.9→6.4s); fork#65/#79 readback/texture accounting.
- **Motion blur memory:** storytold#5439 stream samples past 512MiB, redraw instead of hold (identical output).
- **Proof tooling:** storytold#5807 WASM timing/pixel-diff harness across builds — steal for every subsystem gate.

## Tier 3 / skip
- Fork micro-drafts (#2/#3/#7/#8/#9/#10/#12/#53/#55–#67 etc.): bounded decode, thumbnail decoders, registry reuse — useful checklist, not architecture.
- Upstream correctness/range PRs (blur ranges, lottie, interchange): no engine idea.
- storytold#4311: not a PR (issue/amendment); S8 Classic 3D still unimplemented there.

## What this sweep adds vs #4301 + our plan
1. Eval memo (#4180) + changed-spans (#5764) + live-set (#5150) = incremental invalidation is already being built piecemeal upstream — unify it.
2. ROI (#4135) + bounds-proportional blur (#5409) prove ROI/bounds must be node contracts.
3. GPU session must never die from one frame (#5739/#5407/#5338): attempt/decline/fallback as scheduler primitive.
4. Admission by bytes + pressure response (#5160/#5737/fork#45) beats fixed batch/thread counts.
5. Held drafts #177/#178/#183 remain our differentiators; their risk is identity correctness, not speed.
