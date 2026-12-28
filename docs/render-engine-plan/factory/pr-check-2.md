# Render engine PR check 2 · Terra role, Astra substitute

**Decision** — Measure work first, then bound live memory and keep preview dependencies moving. Remove redundant evaluation and invisible work before growing persistent caches. The seven #4301 drafts have no recorded checks in the sweep. The author withdrew the timing gain. Matching PNGs on two sequences support those cases only.

## Ranked takes

1. **#4303 + #856** — Count evaluations, drawn pixels, copies, transfers, peak live bytes and cancellations by node. Split Classic 3D projection, depth of field, shutter samples and plug-in time. Compare every frame with optimizations off, verify counters preserve fast paths, then time repeated quiet runs.
2. **#4310 + #4312 + #4407 + #885** — Reserve bytes before dispatch across preview, background and export. Count shared allocations once through last release, including GPU fences. Shed speculative work first. Track first changed pixel and peak commit under pressure.
3. **#4103 + #3339** — Coalesce identical requests before dispatch. Promote dependencies of visible frames, detach stale viewers mid-render and cancel only after the last consumer leaves. Stress nested helper reads with all workers busy.
4. **#4180 + #1466** — Share validated property evaluation across cameras, lights, masks, text and shapes. Replay edits and shutter samples against fresh evaluation, including dynamic reads and cycles.
5. **#4135 + #2012** — Propagate required pixels upstream. Separately test hidden work on CPU using exact opacity of an independent rendered cover, preserving matte, expression and other-time reads. Require identical frames and ≥10% full-sequence savings for that skip.
6. **#4308 + #4309 + #4235** — Follow measured copy costs through CPU, WASM and GPU boundaries. Check pixels, bytes transferred and latency before expanding residency or adding parallelism.

**Shared contract** — Resolve requests against an immutable snapshot. A node lookup uses operation/version, ordered input identities, observed dependencies, exact relevant times, region and origin, scale, inherited state, quality, color space, precision and alpha convention. Include the backend when outputs differ. Map validated requests to immutable content-addressed results. Unknown dependencies force recomputation. Draft results cannot serve full quality. With 7 of 15 edited cases wrong in the overview, run cross-edit reuse in comparison mode only.

## Verdicts in sweep order

Take adopts the principle. Adapt changes its scope or mechanism. Reject drops the proposed mechanism. Ignore leaves it outside this engine decision.

| PR | Verdict | Design lesson and graph fit | Risk or gate |
|---|---|---|---|
| #4407 | Take | Feed Windows commit headroom into admission alongside RAM and device budgets. | Free RAM can hide commit exhaustion. Leave room for other processes. |
| #4312 | Take | Charge animated decode frames, sampleImage surfaces and roto mattes to one ledger. | Count backing storage once, including pinned views and scratch. |
| #4310 | Take | Charge plug-in instances, results and decoder GOP windows across jobs. | Evicting live decoder or instance state can break continuity. |
| #4309 | Adapt | Write inputs into guest memory and consume output within a scoped borrow. | Growth, traps or instance reuse invalidate views. Freeze owned results before publication. |
| #4308 | Take | Mutate only exclusive, unpublished buffers for compatible operations. | Aliases, neighborhood reads and pending GPU readers require separate storage. |
| #4307 | Adapt | Rank evictable results by aged recompute cost per reclaimable byte. | Noisy costs and shared storage skew rank. Compare with LRU on real traces. |
| #4306 | Adapt | Cache pure effect prefixes by upstream IDs, parameters, plug-in version and time. | Start with verified stateless API 1 calls without host, layer or other-time reads. Hashing full frames can erase gains. |
| #4303 | Adapt | Take counters and bounded admission. Coalesce matching materialized precomps only. | 99/113 Kinahan precomps drew into parents. Preserve collapse semantics, avoid worker waits and defer key-speed work. |
| #4240 | Adapt | Put the H.264 helper behind an encoder sink with temporary output and atomic publication. | Hook only. Verify reordered timestamps, failure cleanup and clean restart. |
| #4239 | Adapt | Treat trim/undo shifts as candidate mappings. Revalidate local and absolute time dependencies. | Duration, expressions and shutter reads at new edges can change pixels. |
| #4235 | Adapt | Keep compatible Classic 3D effect chains on device through composition. | Price readbacks, VRAM and CPU transitions. Check depth, matte and color parity. |
| #4180 | Take | Memoize camera, light and property nodes per snapshot and distinct evaluation context. | One value across all subframes freezes motion. The reported gain is scene-specific. |
| #4135 | Take | Back-propagate ROI through transforms and effect halos to decode, text, shape and mask rasterization. | Stencils may clear outside bounds. Test wireframes, feather and 3D against full-frame crops. |
| #4119 | Adapt | Cache compiled WASM by module, runtime and target. Schedule opt-in independent row tasks under one budget. | Measure cold JIT, cap aggregate fuel and instance bytes, verify SIMD determinism and tile seams. |
| #4103 | Adapt | Suspend helper callers and schedule neighboring-frame dependencies at viewer priority. | Extra pools alone can saturate. Detect cycles and release scarce execution slots. |
| #4084 | Adapt | Expose Advanced 3D as a shared scene renderer with explicit camera, lights and material inputs. | Preserve renderer-specific depth, transparency and shadow semantics. Widen demand for global interactions. |
| #3790 | Adapt | Negotiate generator bounds and reuse exchange buffers across bounded helper processes. | Untrusted bounds may clip output. Charge each process and default to full extent. |
| #3740 | Reject | Avoid a dedicated parallel exchange-file copy path. Prefer leased shared buffers with a measured copy fallback. | Extra workers contend for bandwidth and delay visible work. |
| #3664 | Adapt | Dispatch independent frames up to declared helper capacity. | Serialize stateful instances and preserve temporal order across cancellation. |
| #3577 | Adapt | Upload native 8-bit sources and retain matte textures until last use. | Make transfer function, premultiplication and alpha versus luma explicit. Never downcast HDR. |
| #3576 | Take | Share read-only temporal frames, bound sampleImage retention and include stores in purge. | Purge must respect live readers and prevent stale jobs repopulating cleared entries. |
| #3339 | Take | Share identical nested renders within a request by comp, time, scale and inherited switches. | Never hold locks across recursion. Parent-dependent projections need distinct identities. |
| #3027 | Take | Give headless and interactive clients the same budget model and report effective limits. | Concurrent jobs must share the process allowance. |
| #2258 | Ignore | Animated WebP belongs in a codec sink. | Verify alpha and frame delays there. No new graph primitive. |
| #2160 | Take | Check decoded dimensions and expanded bytes before allocation, then reserve decode scratch. | Compressed size misses expansion and concurrent animated frames. |
| #2012 | Take | Require adjustment-layer ROI to equal a crop of full composition. Request expanded backdrop inputs. | Global effects need full context. Preserve absolute coordinates at edges. |
| #1996 | Take | Include layer time by default for plug-ins and propagate it through enclosing cache keys. | Static parameters cannot prove time independence or purity. |
| #1918 | Adapt | Reuse Classic 3D atlas entries by source content, format, sampler needs and device generation. | Pointer reuse, repacking and device loss invalidate bindings. |
| #1840 | Adapt | Share capability discovery and calibrated device profiles across hardware sinks. | Keep automatic selection off outside tested quality, bitrate and duration ranges. |
| #1505 | Adapt | Limit exact blur, shadow and composite work to expanded painted bounds. | Coarse wide blur needs a distinct draft key unless proven equivalent. |
| #1466 | Take | Record and validate expression host answers, batch missing reads and share geometric shape bounds. | Bypass clock/random reads. Bound memo bytes globally and check geometry against raster extents. |
| #885 | Adapt | Bound preview concurrency, retained frames and queued disk bytes. Restore full quality on idle. | Cancel obsolete writes. Avoid fixed disk defaults and resolution oscillation. |
| #856 | Adapt | Split into shared glyph outlines/layout, indexed on-demand movie reads, DOF scratch reduction and reversible cache packing. | Key fonts, shaping and fallback precisely. Test seek order and exact round trips. Profile kernels separately. |
| #720 | Adapt | Allocate encoder threads from scheduler slack and keep tile layout stable per stream. | Tiling can change compression and quality. Check repeatability and preview contention. |
| #4977 | Take | Share particle birth textures across shutter samples by actual birth-time source request. | Different births, remaps or source modes must remain distinct. |
| #5323 | Reject | Pass the particle map's existing content ID. Digest external pixels once at ingestion if needed. | Repeated parallel scans consume bandwidth. Include pixel interpretation in identity. |
| #5321 | Take | Share Set Channels source reads by layer, mode, time and region within the GPU graph. | Merging pre-effect and post-effect reads changes pixels. |

**Evidence** — [Overview](../OVERVIEW-4301.md), [sweep 1](pr-sweep-1.md), [sweep 2](pr-sweep-2.md). Read-only upstream PR body checks on #4303, #4306, #4240, #4239, #4180, #4135, #4119, #4103, #1996, #1466, #885 and #856. These are design judgments. No implementation review or local benchmarks.
