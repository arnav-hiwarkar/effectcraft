# Terra check · whole render engine · 28 Dec 2026

**Put proof, demand and resource limits first.** Sweep 2 overweights JIT, flattened precomps and encoder calibration. Its strongest ideas also apply to a cold interactive frame. The overview reports 99 of 113 precomps drawn into their parent, a withdrawn speed claim and wrong frames in 7 of 15 edited reuse cases. Those failures justify a gate. They do not establish which PR caused them.

## Ranked top takes

1. **Compare against fresh full renders** (#5807, #4303). Replay the seven failures in shadow mode. Count evaluations, pixels, copies, transfers, queue delay, peak committed bytes and time to first changed pixel. Separate cold, warm and edited runs. Any false hit blocks reuse.
2. **Share evaluated dependencies** (#4180, #5321, #3339). Start with property, camera, source and geometry requests, including inside collapsed 3D. Share work before allocating surfaces.
3. **Reserve memory before dispatch** (F6, F67, F65, F79, #4310, #4312, #5150). Account for CPU, device and shared allocations through actual release. Include decode and scratch peaks.
4. **Schedule current demand** (#5397, F75, #5386). Promote shared prerequisites, cancel stale branches at safe boundaries, guarantee final refinement and progress for background consumers.
5. **Propagate spatial and temporal demand** (#4135, #5409, #5439, F72). First test independent opaque cover on CPU against Kinahan. Require parity and the overview’s 10% sequence saving before widening that optimization.
6. **Plan backend and ownership together** (#5407, #5338, #5158, #4308). Eliminate avoidable transfers and copies before specializing visible hot kernels.

**Common contract.** A request names an immutable snapshot, sample time, region and quality. Resolve dependencies within that snapshot. For persistent reuse, map a versioned recipe with ordered input digests and observable context to an immutable content-addressed result. Include color transform/profile, precision, alpha convention, sampling, seed, purpose and backend differences wherever observable. Draft never supplies final. Validate dynamic reads before reuse. Unknown reads force recomputation, unknown spatial support requests the full input. Edit spans prioritize work but cannot authorize hits. Keep residency, eviction and queue priority outside pixel identity.

**Reading the tables.** # means upstream, F means fork. Each grouped ID shares the verdict. Take adopts a principle, adapt changes its conditions, reject discards the proposed rule, ignore leaves it outside engine scope. Order within each section follows design priority. Evidence comes from [sweep 1](pr-sweep-1.md), [sweep 2](pr-sweep-2.md) and the [overview](../OVERVIEW-4301.md). Read-only GitHub checks covered the fork open list and selected descriptions linked below. No implementation or benchmark validation.

## Upstream across all three tiers

| PR | Verdict | Design lesson, DAG fit and failure mode |
|---|---|---|
| #5807 | Take ↑ | Compare builds and node outputs against uncached references. Check exact pixels for lossless paths and explicit color/precision tolerances across backends. Timing alone misses seams. |
| #4301 umbrella | Adapt | Keep production fixtures and the shared budget. Prioritize measured hidden work over speculative cache tiers. The stack provides no general speedup estimate. |
| #4303 | Adapt | Keep counters, typed keys and reservations. Coalesce identical ready work before dispatch. Nested waits can exhaust workers and flattened caches miss direct draws. |
| [#4180](https://github.com/storytold/effectcraft/pull/4180) | Take | Memoize property, camera and light per snapshot, evaluation context and exact sample. A frame-wide value freezes subframes. Track expression reads, including sampleImage, and detect cycles. |
| #5321 | Take ↑ | Share source reads by stage, mode, time, region and color domain. Raw and post-mask inputs can differ. |
| #4310 | Take | Charge plug-in instances, results and GOP windows to one governor. Evict idle state only, preserve live references. |
| #4312 | Take | Include animated frames, sampled images and roto surfaces. Charge shared storage once, including pinned backing buffers. |
| #5150 | Take | Release sink leases on undo, close or replacement. Make grace pressure-sensitive. Other viewers may still need the same result. |
| #5737 | Adapt ↑ | Pressure signals throttle admission and trim reclaimable stores with hysteresis. Linux polling alone cannot prevent sudden peaks. |
| #5160 | Reject | A sixteenth per layer cache multiplies across jobs. Allocate from remaining global headroom with per-job fairness. |
| #5397 | Take ↑ | Visible requests outrank speculative fills across viewers. Age queued jobs to prevent starvation. |
| #5386 | Adapt | Let all continuous edits request draft when late. Tag quality and generation, suppress stale presentation and refine on settle. |
| [#4135](https://github.com/storytold/effectcraft/pull/4135) | Take | Propagate requested rectangles backward and coverage forward. Expand for strokes, feather, filters and warps. Empty stencil draws can clear pixels. Preserve wireframe coordinates and full adjustment inputs when required. |
| #5409 | Take | Bound blur by swept transformed support including filter halos. Endpoint bounds miss curved motion and changing projection. |
| #5439 | Take ↑ | Stream shutter samples in deterministic accumulation order under byte pressure. Redraw only replayable inputs or stateful effects can drift. |
| #5407 | Take ↑ | Check binding limits before submission. Split legal tiles or decline locally. Device loss needs separate recovery. |
| #5338 | Take ↑ | Bound 3D overlap tests, simulation tables and particle work before allocation. Switch to equivalent execution without truncating visible items. |
| #5739 | Adapt | On transient OOM reclaim and retry within a bound, then reschedule compatible work. Retry storms stall preview. Discard incomplete results. |
| #5158 | Adapt | Price upload, readback and residency over the whole effect chain. First CPU effect alone misses GPU consumers and resident footage. |
| #4308 | Take | Move unique unpublished storage only for alias-safe kernels after readers finish. Published CAS entries stay immutable. |
| #3339 | Adapt ↓ | Coalesce by local time, scale, inherited switches and parent context. Release locks before evaluation. Preserve direct draws when blending or depth crosses boundaries. |
| #5764 | Adapt | Use ordered active windows to narrow reorder damage. Expressions reading indices, mattes and adjustments can change outside overlap. |
| #4306 | Adapt | Cache pure prefixes separately. Initially restrict call skipping to proven deterministic API-1 calls without host or other-time reads. Include module version and parameters. Hidden state defeats reuse. |
| #4309 | Adapt | Lease checked guest input/output ranges for one call. Growth, traps and retained pointers invalidate views. Publish only validated output. |
| #4119 | Adapt ↓ | Profile visible WASM first. Cache compiled modules by runtime/ISA/configuration, keep fuel and memory limits, schedule independent rows centrally. Cold JIT, cross-row reads and SIMD rounding need parity tests. |
| #4307 | Adapt ↓ | Compare aged saved work per retained byte with simple recency on traces. Shared ancestors distort summed costs and stale expensive entries crowd out live work. |
| #5745 | Adapt | Honor live thread limits as concurrency ceilings. They cannot predict bytes or bound nested pools. |
| #4311 | Ignore | Issue only. Keep Classic 3D projection, depth of field and camera costs separate in traces. No delivered optimization to credit. |
| Unnumbered blur range, Lottie, interchange fixes | Ignore | Keep boundary cases as import and pixel fixtures. No specific reusable engine mechanism identified in sweep 2. |

## Fork · including the micro-drafts

The [fork list](https://github.com/arnav-hiwarkar/effectcraft/pulls) resolves the sweep’s “etc.” and overlapping ranges. **[F66](https://github.com/arnav-hiwarkar/effectcraft/pull/66) is UI registry allocation**, unrelated to simulation hashing. F65 and F67 deserve promotion.

| PR | Verdict | Design lesson, DAG fit and failure mode |
|---|---|---|
| F6, F67 | Take ↑ | Standardize store reports and respect process/container limits. Reports need reservations too or simultaneous jobs oversubscribe. |
| F65, F79 | Take ↑ | Count readbacks at submission and textures through final encoder/fence release. Early refunds hide peak VRAM. |
| F3, F7, F9, F55 | Take ↑ | Bound cumulative header reads, checked cache dimensions and decoded animation bytes. Surface allocation failures before publishing partial frames. |
| F42, F53, F76, F78 | Take ↑ | Deduplicate thumbnail requests, decode at requested size and release idle decoders/project leases. Proxies cannot satisfy full-resolution reads. |
| F45 | Reject | Six-frame cap missed its time goal. Admit by predicted live bytes including decode dependencies and scratch. |
| F75, F50 | Adapt | Scale active timeline drags and share compatible passive-view results. Fit alone misses time, view transforms and fidelity. |
| F72 | Adapt ↑ | Extend solid cover to verified opaque independent surfaces after masks and effects. Prune only covered composite edges. Retain matte, expression, shadow and other-time consumers. |
| [F177](https://github.com/arnav-hiwarkar/effectcraft/pull/177) | Adapt · hold | Reuse moved content only when every observed clock and source mapping agrees. Preserve protected-region duration, absolute expression time and temporal reads. Test ripple and trim against fresh frames. |
| [F178](https://github.com/arnav-hiwarkar/effectcraft/pull/178) | Adapt · hold | Build on F177 with ordered sample times, weights and transitive parent/matte/effect reads. Keep conservative misses for nested blur, path orientation, models, long shutters and unresolved time reads. |
| F43, F44, F54 | Adapt ↓ | Encode matrices and simulation values canonically, share immutable effect prefixes. Preserve meaningful float distinctions and version schemas. Synthetic hash wins have little frame leverage. |
| F8, F52, F61 | Adapt | Share sequence scans, footage fingerprints and parsed metadata by asset revision. External replacement can bypass project edits. |
| F47, F41 | Adapt | Borrow verified disk payloads under a lease and batch recency writes. Eviction must respect readers even with stale timestamps. |
| F74 | Adapt | Treat software adapters as a placement hint. Measure whole-path cost and check CPU feature parity before switching. |
| F1, F24, F25, F30, F51 | Take | Use unique outputs for local keying, self-matte, wipe and channel operations. Read all original channels before overwriting any. |
| F13, F20, F26, F27, F34, F36, F46 | Adapt | Borrow immutable sources for upscale, projection, pin and wipe sampling. Arbitrary remaps can reread overwritten pixels. |
| F28, F31, F32, F33, F39, F57 | Adapt | Recycle particle, blur, mosaic, deblur, shadow and alpha scratch by lifetime. Keep neighborhood inputs intact across tile boundaries. |
| F35 | Take | Lease time-effect samples by exact source time. Limit retained windows or avoiding copies still pins a sequence. |
| F2, F11 | Adapt | Rotate unique decoded buffers or borrow vector backdrops. Respect stride, shared decoder references and isolation groups. |
| F37, F38 | Adapt | Specialize grain display and zero-displacement paths. Check remaining shading, alpha and mode outputs before dropping reads. |
| F12, F14, F16, F17, F18, F21, F22, F23, F77 | Adapt | Fold neutral effects, completed transitions and self-inputs only with an identity proof. Overlays, edge modes and secondary reads can remain observable. |
| F15, F19, F29 | Adapt | Elide neutral color and emboss stages only when HDR range, hidden RGB, premultiplication and rounding survive unchanged. |
| F56, F60, F64 | Adapt | Hoist invariant blend settings and avoid scalar interpolation or glow allocations in hot loops. Never hoist animated values across samples. |
| F48, F59 | Adapt | Send compact immutable request snapshots with explicit preview settings. Missing dependencies or stale defaults can change pixels. |
| F10, F40, F49 | Adapt | Validate audio caches, recover abandoned jobs and use level-specific waveform summaries. A coarse display cannot feed audio-reactive expressions. |
| F63 | Adapt | Keep completed sink artifacts separately verifiable after encoder failure. A readable prefix does not certify a complete stream. |
| [F183](https://github.com/arnav-hiwarkar/effectcraft/pull/183) | Adapt ↓ | Keep calibration in encoder policy only. Require matched device, driver, codec, quality and tested bitrate/length coverage. Sparse passing points cannot guarantee interiors. Keep uncalibrated Auto off. |
| F73 | Reject | Global allocator tuning lacks workload evidence and can increase committed memory. Measure after lifetime fixes. |
| F4, F5, F58, F62, F66 | Ignore | Import borrowing, save numbering, UI search, recovery ordering and widget strings offer no render reuse proof. Keep host lifecycle separate. |
| F80, F90, F96–F99, F101 | Ignore | CI and workflow probes provide no render semantics or performance evidence. |

**Coverage gap.** The sweep gives little direct evidence for text, shapes or color. Separate shaping (font bytes, fallback, language, features and layout) from path geometry, raster coverage, mask combination and paint. Test a font substitution, animated stroke, inverted feathered matte and HDR adjustment across tiled CPU/GPU renders. A paint-only edit should preserve shaping. A display-transform edit should preserve scene-linear pixels unless an upstream node explicitly reads display space.
