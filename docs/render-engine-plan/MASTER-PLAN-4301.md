# Master plan — #4301 × 10WH unified system (2026-12-28 17:45 IST, plan only)

Inputs: Astra 6.3 medium ×3 (`astra1-4301-audit.md`, `astra2-thought-not-done.md`,
`astra3-system-design.md`), Gemini Helium high ×2 via agy (`gemini1-external-steal.md`,
`gemini2-product-proof.md`), Luna tentacles (`tentacle-issue-read.md`, `tentacle-search.md`),
cloud-browser research (`browser-research.md`; Mac Chrome offline, Gemini web not signed in).
Opus 5.6 high challenge QUEUED — Claude weekly limit resets 03:30 IST 2026-12-29
(`opus-queued-brief.md`); no substitution. No code was written for this plan.

## Verdict first

**Neither plan alone is the product. #4301 is a render-engine diagnosis that stops at PNG;
10WH is an export/encoding/reuse system that barely looked at real 3D/plug-in timelines.
Together they describe one system: a single incremental, content-addressed render DAG where
preview, proxy, thumbnail, scopes and export are all sink queries with fidelity contracts,
delivery segments are CAS nodes, one governor bounds every store, and export is mostly
linking work already done idle.** That is the even-better system to build toward — in gated
slices, not a rewrite.

Honest numbers, unchanged: **no universal cold 10×** (measured). Best first export 5.92×
PNG byte-identical (needs 1.69× more = 40.8% of remaining wall); demo 1.50–1.55×, memory
3,876→1,121 MB (measured); HEVC 3.5–6.2× / AV1 3.2× / H.264 2.9× / ProRes 4.5× patched-bench
only, default build stock codecs (measured, bench); VT HEVC 10.7–17.2× not equal-quality,
default-off, modelled equal-luma 9.4×/11.1×; repeat 36.9× held (7/15 wrong frames);
cuts passthrough 12–25× modelled, H08 10.9–15.5× external FFmpeg at 1.59% modelled
eligibility; iterative cache ~30× planning number (modelled); cold graded/FX ceiling
~2.5–4.5× (modelled). #4301 adds no proven speedup: its stack measured pixel identity +
work counters, speed inconclusive (20–35% background load, 30% spread; −21% claim retired).

**The three findings that reorder everything:**
1. **Hidden work > cache cleverness on real projects.** Kinahan P08: FilmMatch WASM ran
   fully covered by an opaque layer, >85% of frame time (44.5–45.2 s vs 2.9–7.8 s without,
   byte-identical; measured diagnostic, upstream). 99/113 precomps collapsed, so S2 precomp
   cache barely applied. Our fork proves solid/panel/footage covers; the missing piece is a
   **rendered-precomp opacity witness** (Astra 1's highest-value experiment, unmeasured).
2. **Classic 3D + collapsed precomps + WASM plug-ins are the real-user cost** (#4311,
   S8.0–S8.6), and our fork plan missed them entirely while optimising synthetic export.
   Conversely #4301 missed encoders (42–68% of demo wall, measured), HW quality parity,
   revision reuse, passthrough — our strongest regimes.
3. **Measurement is the first deliverable, again.** Diagnostic switches currently veto the
   wins (profiling disables occlusion/prefix paths; per-frame timing vetoes held keys —
   Astra 1). S0 counters + S8.0 stage split + H01 four-binary gate come before any new
   mechanism. Merge>measure debt (batch 4 uncompiled, whole-workspace compile unknown)
   freezes speculative merges until truth is established.

## What #4301 gives us: take / adapt / reject

Stack reality (gh-verified 2026-12-28): **0 of 11 stack PRs merged.** #4303/#4306–#4310/#4312
open stale drafts (dirty); #4305/#4313/#4314/#4315 closed unmerged 2026-12-25 cleanup;
#4311 open tracking. Reference implementations only — **never transplant the stack.**
Upstream main is now `b2af70654a77`; fork pin `be9eac266aef` (local `10wh/all` ref
`6af25e988689` differs — pin SHAs, not branch names).

| S-item | Verdict at fork/upstream Dec 28 | Disposition |
|---|---|---|
| S0 counters | PARTIAL (holders ranked, hits/misses, PNG census; no per-job join) | **Take design, adapt**: job/frame attribution, physical vs logical bytes, high-water, child attempts/waits, transfers both ways. Deterministic work-count ratchets (powermove) yes; exact CI failure on any counter rise no. |
| S1 identity | PARTIAL; "Debug-format allocation" diagnosis obsolete (streams into 64-bit FNV already; ~3 ms of 3–6 s frame) | **Adapt for correctness, not speed**: typed evaluated-value bytes, once per node/revision, fold child+external deps (fonts, media version, plug-in code, tone), algorithm-version salt, MemoHash≠CacheHash (Graphite). |
| S2 precomp cache + single-flight | PARTIAL, selected job-local reuse DONE in fork; misses can still race | **Adapt**: group exact demands before fan-out (grid duplicate census first); never block rayon workers on nested waits (deadlock — we do better); committed-only admission (Lumit); flush unkeyed scratch. |
| S3 effect-prefix + plug-in skip | PARTIAL; static backdrop reuse we-do-better | **Adapt**: chained prefix hash, pure-call memo only with declared determinism/time/aux inputs (#1996), never cache traps/stateful. |
| S4 cost eviction | PARTIAL; plain-LRU premise obsolete (upstream scan protection #4824) | **Adapt**: cost-weighted (staleness×bytes÷recompute) for FX/precomp; SIEVE/S3-FIFO only for uniform-cost tiles/glyphs/GOP — never evict a 13 s frame like a 2 ms solid. |
| S5 pool + narrower pixels | PARTIAL (selected byte data, half preview; general CPU pool + f16 cache NOT DONE; GPU still f32) | **Adapt**: (size,stride,format,device) pools, CoW shared hits, benchmark zeroing; f16 only as separately-approved numerical recipe with new identity + quality proof; SDR Rgba8Unorm + packed NV12/P010 sink is the real floor (132.7→12.4 MB/4K, measured bytes). |
| S6 one governor | PARTIAL; admission we-do-better (credits/receipts); 5+ stores unregistered (GOP, WASM instances, GIF/WebP, sampleImage, roto, GPU pools) | **Take**: register every store, atomic reserve of a complete progress step, charge to last consumer+fence, degradation ladder, never wait holding partial grants. Live pain: #5234/#5235/#5160. |
| S7 GPU residency | PARTIAL; eligible desktop display DONE upstream; CPU step still readback+re-upload | **Adapt**: count every transfer incl. fallback; blank-target elision; resident chains; zero-copy import only after packed sink measured on real HW. #4315 GPU crashes = never port blind. |
| S8 3D/motion blur | Original Adv-only scope WRONG; amendment S8.0–S8.6 + #4311 is the real item; mostly NOT DONE | **Take S8.0 first** (camera/projection/DOF/sample/guest split, load-independent counts), then 8.1 camera-once (#4180 open), 8.2 invariant transforms, 8.4 retained local cards reprojected fresh (never rewarp sampled pixels), 8.5 still-certified sample reduction, 8.A stable shadow/geometry reuse. Depth bands flag-only with occlusion proof. |
| S9 interactive latency | PARTIAL; inactive pruning DONE; cancel checked only after return | **Take**: epoch mid-render cancel at layer/tile/sample boundaries, committed-only admission, zoom-stable surface, idle settle/refine, structural sharing; preview p95 first-pixel is its own metric. |
| S10 decode | PARTIAL; direct pool substitution WRONG (rayon lock re-entry, #4074; #4313 failing reads) | **Adapt**: per-source ordered queue, shared plain/masked entries, seek census before cursor bank (H09 15.72× conditional); isolate interactive seeks from export cursors. |
| S11 WASM plug-ins | NOT DONE (wasmi interpreter, ≥5 copies/call, 1 core) | **Coordinate, don't compete**: upstream #4119/#5807/#5808 wasmtime active. Ours: in-place guest memory (#4309 concept), instance cap, pure-call memo, OpenFX-style ABI v3 contract (RoD/RoI/frames-needed/identity/tiles). JIT row-tiles only bounded + halo-proven. |
| S12 ROI/SIMD/build | PARTIAL; categorical GPU-ROI refusal obsolete | **Adapt**: backwards extent/halo propagation as effect+plug-in contract; key partial products by origin/extent; pulp runtime dispatch; global target-cpu raise is a release decision, reject by default. |
| Hidden layers (#4305) | PARTIAL, safeguards we-do-better; rendered-comp alpha proof missing | **Take/adapt — top experiment**: opacity witness for independent rendered precomp, reuse buffer on success or failure, strict-read preservation. |

**Reject outright:** stack transplant; S2-first ordering; blanket key rewrite as speed lever;
caching every prefix; profiling-based benefit claims; velocity approximation in final
renders; fixed-grid segments; encoder hints/QP maps (incl. H49 exemption); AAC splice;
header patching to force splices; fuzzy cache hits; blind HW default-on; silent fallbacks/
downgrades; copying GPL/AGPL code (Lumit/powermove/Blender/Natron/Olive = clean-room
concepts only); shm with GPL encoders; second WASM JIT; universal cold-10× claims.

## What we missed (both sides)

**Fork missed:** Classic 3D/collapsed precomps (#4311); rendered-comp occlusion; unregistered
memory stores; preview epoch-cancel + committed-only admission; WASM copy elimination +
plug-in memo; real production project in corpus; Lumit/powermove entirely (zero mentions in
71 research files — Gemini 1); expression-engine rebuild check (Lumit PR #52: 370 µs→1.08 µs
external measured; verify `boa_engine` per-call rebuild — unmeasured in EC, rig is 36–50%
of demo CPU); Blender 5.3 shared decoder pool + opaque-alpha cull; Vello sparse strips
(MIT/Apache) for shape/text raster; FFmpeg 8 Vulkan compute codecs (sidecar).

**#4301 missed:** encoders/HW-choice/quality parity; export-as-linking (closed-GOP CAS,
splice, soundtrack-only first slice, passthrough, occupancy/TOCTOU proofs); fused packed
sink; allocator contract; admission receipts; licence/helper sidecar boundary (its
`unsafe_code=forbid` wall is wrong for out-of-process helpers); reuse-correctness rigor
(7/15 wrong frames); 2025–26 external leaps; active Adobe patent flags (US 9,077,970 /
9,235,873 / 11,847,492 — flag to Arnav, clean-room prior art).

**Both missed (browser + Gemini + Astra 3 synthesis):**
- Graph compiler: IR rewriting (CSE across precomps, constant folding, fusion beyond
  pointwise) + schedule-as-decision (Halide) — cold-render memory-traffic removal.
- Retained/symbolic scene: vector/text/mask/SDF stays symbolic until sink forces raster at
  sink resolution (Graphite) — plausibly largest cold motion-graphics win (unmeasured).
- Incremental computation: per-property/keyframe-interval invalidation + value-based early
  cutoff (hash equal → stop dirty propagation).
- Delivery-miss propagation through visibility/time (Astra 3 #1): a linked group's time
  range may still owe matte/expression/blur/history reads to a neighbouring miss.
- Adaptive retention level (Astra 3 #2): when flattened picture misses everywhere, cache
  exact local cards/prefixes/mattes that still feed all outputs; never double-count savings.
- Cross-client flight transfer (Astra 3 #3): export subscribes to in-flight exact preview
  producer; speculative group yields verified children when cut moves. Within-job first.
- Temporal AOVs (motion/depth/ID/occlusion) for reprojection/shutter/preview frame-gen;
  export quality-gated. Multi-resolution ingest ladder as CAS nodes (proxy/mezzanine/mip).
  Frame-graph pass lifetime/aliasing + heterogeneous CPU/GPU/NPU/encoder scheduler with
  cost+power model. Process isolation for export/cache-fill (powermove child jobs).
  Idle/speculative fill as first-class scheduler feeding preview AND export (AE/Lumit/
  powermove all ship it). Audio as DAG nodes; thumbnails/scopes/waveforms as sink queries.
  Observability: per-node timestamps, cache-hit accounting, regression corpus budgets.

## What we do better (keep, don't regress)

Regime separation (PNG exact / video matched-quality / conditional reuse — never multiply
across); measured/modelled/unmeasured discipline + numeric kill criteria + eject rules
(QUALITY-GATE); G1–G6 correctness gates (BD-rate, metadata/10-bit truth, atomic publish);
reuse proof architecture (H05 512 histories, H22/H23 occupancy, H62/H63 CAS/TOCTOU, H90
player matrix) far beyond S1/S2; HW-as-choice with probe/calibration/fallback/receipt;
out-of-process helper isolation; credit admission + receipts; non-deadlocking batch
scheduling; draw-less/occlusion safeguards; bench harness. #4301's measurement honesty
(real project, pixel hashes, counters, retraction) is adopted and extended (ABBA×5,
four-binary gate, eligibility denominators, interactive + tight-memory suites).

## Old / obsolete — retire these claims

#4301 snapshot @3e98b237 (v0.26) line numbers/status; "precomps never cached" as headline
cause; key-format cost as lever; plain-LRU premise; uncapped-export premise (partially
superseded); Adv-3D-only S8; S10 pool move; byte-identical as only correctness gate;
whole-frame MFR as main parallelism; uncompressed RAM/disk cache; CPU row-tiles as
architecture; f32 everywhere; accumulation motion blur as only path; collapse-transforms
as special case (it's graph rewriting); proxy/export as separate pipelines; fixed GOP/tiers;
interpreter dispatch; full-frame hashing. Our side: Jan-2 Astra-limit claim (Astra up),
5.92× as "the" headline without regime, any summed multipliers, batch-4-as-landed.

## The unified better system

**One incremental CAS DAG, many sinks.** Snapshot+dependency record per request (typed
evaluated values, ordered edges, external fingerprints, fonts/LUTs/overrides/seeds/code+
plug-in versions, expression reads, time mapping, shutter, history, camera/backdrop).
Unknown dynamic reads → conservative bypass. One lookup/admit/invalidate interface, typed
records, immutable payloads, leases — but **equality at one level authorizes only that
level** (source sample / picture-prefix / region-surface / packed planes / delivery unit /
assembly each carry their own identity; rated streams include complete rate history).
Validity (exact deps) and damage (forward change mapping) answer different questions;
clean hints never authorize reuse.

**One scheduler + one governor, different regimes.** Typed demand (deadline, snapshot,
quality, priority, cancellation). Hits first; group equal misses before fan-out; waiters
yield workers; cancel only after last subscriber detaches; publish only on current ticket.
Preview: latest visible ROI, labelled lower scale, refine exact when idle, committed-only
admission. Export: pinned snapshot, every sample, bounded reorder, continuous encoders in
order, idle fill preemptible + disk-capped + separately charged. Governor reserves a
complete progress step atomically across workers/host bytes/VRAM/decoder-encoder slots/
staging/queues; estimates reconciled vs RSS/device high-water; refusal ladder: drop idle →
trim pools → evict low saved-time/byte → reduce concurrency → serial reference → report.
Separate disk quota; unified-memory counted once.

**Link, don't re-encode.** Resolve Auto/Hardware/Software × intent first (Auto only with
probe + calibrated row, else software + receipt; forced never silently overridden).
Prefer verified whole-video for audio-only edits; passthrough only with exact timing/
stream/random-access proof; mixed linking starts with independently restarted
constant-quality closed groups, validated IDR independence, canonical headers, exact sample
maps; reject CRA/RASL ambiguity, capped/VBV, unproven controller continuity; re-encode
uncertain boundaries; never splice AAC (cache PCM, encode once); atomic CAS publish,
verify-on-read, corrupt-entry eviction. Receipt: route, rejections, hit coverage by level,
bypasses, peak budgets, quality evidence, wall-from-last-edit + seed-inclusive waits.

**Fork vs upstream:** integration, corpus, helpers, policy, defaults stay fork. Upstream
proposals (Arnav/Fred claimed: memory/plugin/encoding/exporting) as separately reviewable
slices: counters+reproductions → dependency/read contracts → cancellation/single-flight →
ROI conformance → governor adapters / plug-in ABI v3 / encoder port RFCs. No stack
transplant, no upstream action without Arnav/Fred.

## Thought-but-not-done backlog (deduplicated)

Full register with status/evidence/next measurement/kill/dependency: `astra2-thought-not-done.md`
(A–G experiment groups + K rejected/parked; 105 H + 18 K tracker items). Headline groups:
- **Truth debt:** pinned-build compile verdict, batch-4 `3a922f5d7` suites, batch-2 suites,
  10 deferred r2328 candidates triaged individually, dead-workflow cleanup, H01 four-binary
  gate, H02/H03/H10 censuses, S8.0 split, grid duplicate census, title batch-edge holds.
- **Cold avoidance unproven:** occlusion witness, Classic 3D 8.1–8.5, prefix reuse,
  expression-engine audit, retained-vector spike, graph rewriting/fusion schedule, Vello
  screen (only if raster ≥10% wall), allocator contract (mimalloc RSS failures noted).
- **Video:** H13 one FFmpeg pipe + H14 BD oracle, helper qualification (≥1.5× encoder,
  ≥1.30× whole, ≤+2% BD), AVC start-quality defect, H09 seek census, H08 targeted only.
- **Reuse held:** H07 500-trace eligibility (zero usable histories today), H05 512-history
  fuzz, held #177/#178, H67 soundtrack slice, H23 occupancy (libaom differed 247/256
  external), H62/H63/H90, #183 calibration ranges.
- **HW held:** real-device calibration Mac/AnayPC/Intel/AMD, VT equal-rate+payload,
  Main10 truth (H72), fault injection, player seams. Headless VM proves zero GPU/HW.
- **Killed/parked (reversal needs cited evidence):** fixed grid, encoder hints/QP maps,
  AAC splice, blind HW, parallel VT same-engine, zero-copy before packed sink, warm daemon,
  WGSL codec, AI upscale, per-pixel damage final export, APV/JPEG-XS helpers, hints-saliency/
  preset-autotune/hw-probe-matrix ejects, needs-evidence batch items.

## Phased plan from here (no code until Arnav says go)

Owners: Astra = audit/census/design/verify; Gemini/Neon = external/product research;
Opus = challenge/debate + coding when authorised; Luna = coordination/babying/evidence.
Every phase: flag-off default, one reference bypass, wrong frame = veto, measured/
modelled/unmeasured labels, kill criteria enforced, no merge without gate evidence.

**Phase 0 — Truth (blocks everything).** Pin SHAs; compile verdict for head + batch 4;
merge-freeze on speculative product code; H01 four-binary gate (main/head × stock/patched,
hash-asserted, ABBA×5, ≥15 scenes, reject steal >3%/drift >5%/tracing >2%); S0+S8.0
counters with diagnostic-veto fix; grid duplicate + title-edge + demo-drain censuses;
H07 eligibility collection design. Kill: tracing >2% or control drift >5% → fix harness first.
**Phase 1 — Shadow planning.** Typed proofs/demand/governor estimates recorded, no reuse
change; replay 15 wrong-frame failures; H05 mutation suite; zero wrong/unsafe hits, 100%
dirty recall, ≤2% missed eligible, critical mutants 100%. Kill: any unsafe hit → quarantine class.
**Phase 2 — Bound and avoid.** Governor registration of all stores + admission/cancel;
occlusion witness experiment; within-job single-flight; preview epoch-cancel +
committed-only admission. Gates: occlusion ≥10% paired slice wall or stop; grid <13.1%
removable or <1.15× paired → stop; preview p95 first-pixel −20%, zero stale, ≤2% export regression.
**Phase 3 — Follow measured bottleneck (parallel, independent).** Classic 3D 8.1/8.2/8.4;
WASM copy isolation → ABI v3 proposal; prefix reuse; pools/CoW; decode queue; expression
audit; ROI/halo contract; packed NV12/P010 sink. Retain bar: ≥10% target whole-wait, ≤2%
dense regression, no budget breach (helpers: ≥1.5×/≥1.30×/≤+2% BD as above).
**Phase 4 — Link conservatively.** H67 soundtrack slice opt-in first (≥2× geomean, worst
≥0.95×, skew <15 ms); partial CQ only after H05+H07+H23 pass (1,024 occupancy configs,
exact fresh equivalence); passthrough targeted; HW Auto only with calibrated rows on real
silicon. Kill: eligibility ceilings <10% waits/<15% edits → stop broad reuse; dirty+link
>10% cold → no 10× iterative claim.
**Phase 5 — Combine selectively + bigger bets.** Cross-client flights, adaptive retention,
idle speculative fill, process-isolated export/cache-fill, ingest ladder, retained-vector,
graph rewriting/fusion schedule, temporal AOVs, frame-graph scheduler — each independently
gated, retire complexity without independent user benefit. Fault-inject cancel/stale/disk/
device/helper death: zero partial publications, deadlocks, leaked leases.
**Upstream track (parallel, Arnav/Fred-gated):** counter schema + minimized repros →
contracts → RFCs (governor, plug-in ABI v3, encoder port, preview UX). Coordinate on
#4301/#4311 and open upstream PRs before overlapping work; don't reimplement #4119/#4180/
#4135/#5160/#5158 etc.

## Decisions only Arnav / Fred can make

D1 upstream sequencing vs #4301 stack author (recommend: coordinate, fresh clean slices for
abandoned gaps). D2 licence/patent/helper distribution (recommend: craft fallback + opt-in
LGPL sidecar, GPL pipes-only/user-supplied; Adobe patent review flagged, don't stall).
D3 BD-rate budgets per contract. D4 Auto HW default UX (recommend Auto=software+receipt
until calibrated). D5 unsafe boundary + mimalloc/x86-64-v3 shipping. D6 f16 storage +
PNG byte-vs-pixel identity. D7 three-pillar priority (crash/memory/real-user lag →
revision reuse → honest cold/HW) vs cold-first. D8 real-hardware access + quota budget.
D9 formal H49 kill. D10 production-project corpus fixture (Kinahan or equivalent).
D11 batch-4/held-draft disposition (compile-verify, hold behind gates). Plus: when coding
resumes, lane scale/model mix, and whether Opus challenge (03:30 IST Dec 29) gates Phase 0.

## Opus challenge — queued

Opus 5.6 high, on quota reset 03:30 IST 2026-12-29: attack this plan + lane outputs —
wrong/over-built/under-ambitious/missing system, cut/reorder/add, correctness/
maintainability. Output `opus-challenge.md`; Eve folds accepted points in. Until then this
plan is **provisional** in exactly that one respect; everything else is ready for Arnav's call.
