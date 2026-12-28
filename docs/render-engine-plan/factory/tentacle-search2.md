# Tentacle search 2 — render-engine references (2026-12-28)

Research only. Live GitHub state checked 2026-12-28 via `gh` (read-only); web sources below.

## 1. storytold/effectcraft #4301 + PR stack — VERIFIED LIVE

- Issue **OPEN**, untouched since 2026-11-30: "Render speed and memory: where frame time goes…" by matthewdonsemail-lab. Core diagnosis: repeated/copied work, not missing GPU — precomps never cached (re-rendered per request, N× under motion blur), every buffer f32 RGBA 16 B/px with no CPU pool, Adv3D rebuilds scene+shadow maps per sample, WASM plugins interpreted single-core with ≥5 full-frame copies, any CPU step in GPU frame forces full readback/re-upload, cache keys rebuilt per frame via `Debug`-formatting property tree, layers strictly sequential + uncapped parallel export frames.
  https://github.com/storytold/effectcraft/issues/4301
- Stack status (all draft, base=main, **none merged**):
  - OPEN drafts: #4303 (S0 counters/S1 keys/S2 precomp cache/S6 bounded export), #4306 (S3 skip unchanged plugin/effect-prefix cache), #4307 (S4 cost-per-byte eviction), #4308 (S5 in-place shared buffers; only one touched since Nov, 2026-12-21), #4309 (S11 WASM in-place), #4310 + #4312 (S6 memory governor rest).
  - CLOSED unmerged 2026-12-25 (cleanup sweep): #4305 hidden-layer skip, #4313 S10 shared decode entry, #4314 S8 Adv3D shadow maps once, #4315 S7 GPU readback/hidden skip.
  - #4311 (S8 expanded: Classic 3D + collapsed precomps) issue still OPEN.
  https://github.com/storytold/effectcraft/pull/4303 · https://github.com/storytold/effectcraft/issues/4311
- #4303 evidence honesty: byte-identical pixels, but **no clear speed/memory gain** on Kinahan project (busy desktop, 30% run spread); S2 reuse works but 99/113 precomp layers are Collapse-Transformations (cache inapplicable), only 3 static flattened; keys now ~3 ms of 3–6 s frame → real cost is effects/3D/plugins/compositing (S3/S5/S7/S8). Author's own note: cheap wins reuse already-cheap work; measured cost = Classic 3D + FilmMatch plugin.
- Implication: stack is stale (base main @3e98b237, Nov 30) and partially superseded by Dec 25 10WH merges (e.g. #5674 cache-key/precomp, #5694 byte-aware admission, #5677 3D sample reuse — all merged). Rebase/re-measure before reviving; don't assume gaps still open.

## 2. Lumit / Powermove

- **Lumit** (docs, crawled today): comp compiles to internal **DAG/evaluation graph** per frame; identical/duplicate layers (incl. duplicated precomp) rendered once, output reused. **Content hashing** of every work item (source, transforms, effects, preview resolution; not name/time-position) → hash-equal = reuse cached texture; undo re-asks old hashes. Bottom-to-top, referenced/invisible layers pulled on demand; collapse draws nested layers inline. v0.4.0: node-graph comps, time-reading boxes (Echo/motion blur read input at needed times), GPU+RAM memory budgets that ease cache fill before OOM.
  https://docs.lumitlab.com/engine/render-pipeline/ · https://lumitlab.com/releases/0.4.0/
- **Powermove** (separate app, iterative-computer): Rust + GPUI + **Metal GPU engine**, tiny kernel, everything else extensions; FFmpeg + VideoToolbox HW decode, proxies, background render cache, out-of-process export. Claims (vendor, unverified): 6× less RAM, 65 vs 18 fps scrub, 3× faster MP4 vs AE on identical 1080p. Apple-silicon only; no AEP/plugin compat. Note #4303 clean-room note: Lumit/Powermove cited by name only, source not read — keep that boundary.
  https://github.com/iterative-computer/powermove · https://www.trypowermove.com/

## 3. After Effects: MFR / Speculative Preview / Compute Cache

- **MFR**: frames rendered in parallel across cores (preview + Render Queue), dynamically sized by cores/RAM/GPU; reserve-CPU slider 0–70% (default 10%). Adobe's own table: ~1.2–1.5× (4–6 cores) to 2.5–4× (16–64 cores) — parallelism alone is not 10×.
- **Speculative Preview** ("Cache Frames When Idle"): after idle delay (default 8 s) renders around CTI / work area / full duration into preview cache; edits invalidate affected range.
  https://helpx.adobe.com/africa/after-effects/desktop/render-and-export/multi-frame-rendering/multi-frame-rendering.html
- **Compute Cache API** (SDK): thread-safe, keyed cache for expensive effect data, unified with AE's other caches for memory balancing; eliminates redundant compute across MFR threads; persists A/B parameter states; **multi-checkout** lets a frame thread use values other threads are concurrently computing instead of serializing (wait_for_other_thread flag); not stored in project.
  https://ae-plugins.docsforadobe.dev/effect-details/compute-cache-api/
- Takeaway for EffectCraft: the trio = bounded frame parallelism + idle speculative fill + single-flight keyed compute cache (cf. #4303's claim/wait + Lumit hashing). None is exotic; all three together are the baseline.

## 4. Halide autoscheduling

- Halide separates **algorithm** (what) from **schedule** (tiling, fusion/compute-at, parallelism, vectorization, storage). Adams et al. 2019: beam/tree search over a much larger schedule parameterization, guided by learned cost model trained on 100k's of random programs/schedules; ~2× faster than prior autoscheduler (≈2×+ with autotuning), first to beat human experts on average. Mullapudi 2016: heuristic autoscheduler using bounds analysis, seconds, no autotuning, competitive with experts CPU+GPU.
  https://halide-lang.org/papers/autoscheduler2019.html · https://halide-lang.org/papers/halide_autoscheduler_2019.pdf · http://graphics.cs.cmu.edu/projects/halidesched/mullapudi16_halidesched.pdf
- Applicability: not "adopt Halide" — steal the model: declare per-effect properties (pointwise/neighborhood radius/reduction, bounds fn), then a scheduler chooses fusion, tiling, compute-at granularity, CPU/GPU placement by cost model + measured autotune on the actual comp. Fusion of pointwise chains is the cheap 80%.

## 5. Natron ROI

- Demand-driven, region-based: request flows **up** from Viewer/Writer; `renderRoI(time, view, render scale/mip level, RoI rect, planes, bit depth)` computes only needed pixels; RoD (where defined) vs RoI (what's needed) vs format; `getRegionsOfInterest`/`getFramesNeeded`/`isIdentity` actions (OpenFX-shaped); identity short-circuit; node hash = knobs-age + input hashes → downstream invalidation + cache key; per-pixel bitmap of cached rects so only missing rects render; proxy = power-of-two mip levels.
- Natron 3.0 (unreleased) redesign lesson: replace deep recursion+TLS with request pass building per-node task DAG + global thread-pool scheduler + fixed-size **tile cache** (mmap); docs recommend porting in order: single entry point → dependency graph → value-based hashes → tiled cache; concurrent scheduler/per-frame clones last. Also warns 3.0 cache gaps not to inherit.
  https://natron.readthedocs.io/en/rb-2.6/maintainers/rendering.html · https://natron.readthedocs.io/en/rb-2.6/maintainers/evolutions/render-engine.html
- Takeaway: ROI + identity + mip/proxy is how interactive zoom/crop gets fast; EffectCraft full-canvas buffers are the opposite pole.

## 6. Blender compositor pools / execution models

- Evolution: legacy **tiled** (execution groups, output→input, per-pixel) → **full-frame CPU** (all ops buffered, input→output, output buffers created on first read and **freed when last reader finishes** → lower peak memory on long trees; multithreaded ops) → **real-time GPU** compositor (Omar Emara, 3.5+) now becoming the unified compositor, CPU compositor being removed/replaced by realtime-based one (2024 forum). GPU tree scheduled to minimize VRAM/textures per shader, split into multiple shaders; precision auto (half viewport / full final).
  https://projects.blender.org/archive/blender-archive/commit/9adfd278f7487798f1b0124c7e44cf9934b4ba54.patch · https://forum.blender.org/t/improved-render-compositor-feedback-and-discussion/33377/56 · https://forum.blender.org/t/real-time-compositor-feedback-and-discussion/25018?page=6
- Takeaway: liveness-based buffer freeing (refcount of readers) + scheduling for minimum live VRAM is the pool discipline EffectCraft lacks (no CPU pool per #4301; GPU texture pool 256 MiB exists). Full-frame beat tiled on speed; tiles win only on memory/ROI — choose per regime, don't dogmatize.

## Headlines for the factory

1. #4301 stack: 7 open stale drafts, 4 closed-unmerged, 0 merged; partially superseded by 10WH merges — audit before reviving, rebase cost is real.
2. Convergent architecture across Lumit/AE/Natron/Blender: content-hashed DAG + single-flight cache + bounded parallelism + liveness-freed pooled buffers + ROI/mip for preview + idle speculative fill. No single trick; the stack of them is the engine.
3. Halide's lesson is scheduling as search over declared effect properties (fusion/tiling/placement), autotuned by measurement — fits a cost-model lane, not a rewrite.
4. Vendor speed claims (Powermove 3–6×, AE MFR 1.2–4×) bound expectations: parallelism/cache alone ≠ 10× cold; 10× lives in reuse/speculative/HW regimes.
