# Tentacle deep-read: storytold/effectcraft#4301 (plan only, 2026-12-28)

Source: `issue-4301.md` (909 lines: body + 11 comments, all by matthewdonsemail-lab, 2026-11-30).
Engine read at upstream main `3e98b237` (v0.26.0). Cross-checks below at local `10wh/all`
(`6af25e988689`; note `fork/10wh/all` = `be9eac266aef`, local branch is behind/different — verify
against `be9eac2` before acting) + upstream PR state via `gh` 2026-12-28.

## Headlines

1. **Thesis:** slow export/preview = repeating + copying work, not mainly missing GPU. 7 root
   problems: precomps never cached; all buffers f32 16 B/px, no pool; Advanced 3D rebuilds
   scene per motion-blur sample; WASM plugins interpreted (wasmi), 1 core, ≥5 full-frame copies;
   any CPU step in GPU frame = full readback+re-upload; cache keys Debug-formatted per frame;
   layers composited strictly sequentially, CPU export frames uncapped parallel.
2. **Spec S0–S12** (dependency order S0 counters → S1 identity → S2 precomp cache → …) is a
   complete, file-level, test-level plan. A stacked draft series #4303–#4315 was built in one day
   and **paused**; none merged (see status below). The stack's own measurement killed its
   headline: no clear speed gain on Kinahan, because 99/113 precomps are collapsed (S2 can't
   apply) and a hidden full-frame WASM plugin was >85% of frame time.
3. **The real finds are in the comments, not the body:** hidden-layer skip (new item, ~13 s/frame
   unseen work), Classic 3D + collapsed precomps are the production cost (S8 expanded to
   S8.0–S8.6/S8.A in #4311), keys are only ~3 ms of a 3–6 s frame after S1, allocation is
   130–211 MB/frame, and the measurement machine was biased (30% spread) so **no timing in the
   issue qualifies any speedup** — only pixel identity + work counters hold.
4. **Cross-check: the 5 load-bearing claims still hold on `10wh/all`** (details §5) — our fork
   did not fix S1/S2/S5-format/S6-uncapped/S11-runtime; it added mimalloc + admission machinery
   around them. #4301 is stale in versions/line numbers and in assuming others' PRs land, not
   in its diagnosis.

## 1. Every concrete proposal

### Round 1 priorities (body §6)
- P0 instrument: live bytes, allocations, cache misses, nested-comp evals, CPU↔GPU bytes/frame (#2871).
- P0 cache/memoise precomps by content identity + merge identical in-flight requests (#2275/#3339).
- P0 pool CPU buffers; cap export frame admission by byte budget (not uncapped `par_iter`).
- P1 per-node dependency key updated on change, not `format!("{:?}")` per frame.
- P1 ROI/ROD through effects + WASM ABI (OpenFX model), cropped intermediates (#4135).
- P1 keep GPU chains on GPU, count every readback.
- P2 build motion-blur-invariant resources once/frame in Advanced 3D (#4180 camera).
- P2 f16/8-bit storage where output unchanged; f32 only where maths needs it.
- P2 fewer WASM ABI copies, then JIT runtime + tiles across cores (#3206).
- P3 optional velocity motion-blur preview, labelled, accurate path kept for final.

### Round 2 spec S0–S12 (comment 2) — practice in one line each
- **S0 Count work:** deterministic per-frame counters (bytes/buffers allocated, hits/misses,
  key-build time, nested evals, CPU↔GPU bytes, live bytes/holder); CI fails when a count rises.
- **S1 Identity:** streamed 128-bit hash of raw evaluated-value bytes (blake3 already transitive,
  or extend disk-cache `Hash128`), per-node hash memoised vs project revision, parents fold child
  hashes, algorithm version in every key. Alt: powermove revision counters (same-time only).
  Advice from Parallel research: combine — cheap change detection + content identity where reuse
  crosses time/uses. Nuke op-hash = closest production precedent.
- **S2 Precomp cache + single-flight:** comp key = comp hash + local time/scale/bit depth; one
  route for every use (CPU, GPU, frame-blend = 2 keys, Adv3D per sample time); second request
  for in-flight key waits. Guard: cache only unchanged/stable (Flutter: after 3 frames); flush
  keyless precomp working buffers (Lumit #754).
- **S3 Effect-prefix cache + plugin skip:** chained hash per effect output (edit last effect →
  rerun only it); skip WASM call if plugin+params+input hash unchanged — **must respect #1996:
  time-dependent plugin never skipped across frames**; only committed renders fill cache.
- **S4 Cost eviction:** evict by staleness × bytes ÷ recompute cost (accountant already ranks
  this way across holders; layer cache is plain LRU to ¾ budget); admit only committed
  non-playback renders; pin displayed frame + playhead window. Caveat: eviction papers are
  web/storage traces, not editor workloads.
- **S5 Pool + narrower pixels:** pool keyed by (w,h,format), returned on drop, trimmed under
  pressure; cache hits as shared `Arc` + copy-on-write, not clones; layer-cache entries f16,
  8-bit sources stay 8-bit, GPU `Rgba16Float` where identical; separate experiment: global
  allocator (mimalloc/jemalloc; snmalloc for cross-thread frees). Keep f32 accumulation
  (motion-blur sums, depth). No paper found on repeated half-precision compositing error.
- **S6 Bound export + one governor:** admit export frames by estimated peak bytes + bounded
  render→encode queue (rayon has no bounded queue; semaphore/channel in front); register GOP
  caches, WASM instances (cap pool), GIF/WebP, `sampleImage`, roto, GPU pools with accountant,
  each with eviction callback. Narrowed by #4226 overlap: reuse existing
  `EFFECTCRAFT_CPU_INFLIGHT`/Auto cap (#1763/#3458), extend to uncapped branch only.
- **S7 GPU residency:** schedule CPU steps before/after GPU segment instead of mid-frame
  readback; unavoidable readbacks async+pooled; desktop display without readback (egui fork);
  periodic GPU submit inside long frames.
- **S8 (original) Adv3D once/frame:** geometry/textures/shadow maps invariant across shutter
  built once; running-sum sample accumulation.
- **S8 expanded (#4311, Classic 3D):** S8.0 measure one Kinahan frame split camera/re-projection/
  DOF/samples/plugins first; S8.1 camera once/frame on #4180; S8.2 Classic 3D transforms
  once/frame, re-project only shutter-moving layers, running sum; S8.3 cheaper DOF (depth-sorted
  scene or depth bands, pixel/tolerance proof); S8.4 keep projected cards across frames (static
  layer under moving camera re-places cached card — 3D counterpart of S2 for collapsed precomps);
  S8.5 adaptive samples (still layer = 1 sample; velocity-blur preview-only labelled);
  S8.6 plugins in 3D beats → S11/#4119, not reimplemented; S8.A original Adv3D item.
- **S9 Interactive latency:** per-viewer epoch checked at layer/effect boundaries; drop inactive
  tab's queued jobs (#4185); reuse full-scale cached frame scaled/cropped while dragging (or
  derive lower scale from cached higher) instead of re-keying all layers; idle "settle"
  full-quality render yielding to interaction; structural sharing so an edit doesn't copy its
  comp (docs: 8–20 ms/property in 5,000-layer comp).
- **S10 Decode:** serve per-file lane requests in presentation order; size GOP window to lanes;
  one decoded entry for plain+masked use; read-ahead on decode pool — **tried and reverted**
  (inline decode skips per-source queue, deadlock risk #4074; must go through
  `SourceSlot::enqueue`). HW decode explicitly out of scope (`unsafe_code="forbid"`, gap 15).
- **S11 WASM:** first remove ABI copies (write guest memory once, read once, no fallback clone),
  then benchmark compiling runtime (Wasmtime/Cranelift, #4119) vs wasmi on real plugins; tile
  frame across instances. Check Wasmtime embedding vs `unsafe_code="forbid"`.
- **S12 ROI/SIMD/build:** ROI through CPU path + layer key; explicit-lane hot loops (premultiply,
  over, blur, f32↔f16↔u8; `pulp` already transitive, `std::simd` nightly-only); higher
  `target-cpu` baseline or runtime dispatch — **release decision for maintainers**, not a render PR.
- **New item (not S0–S12): hidden-layer skip** — skip layers fully under an opaque normal-blended
  full-frame layer above (#4305 CPU, #4315 GPU walker). Needs own spec/backing.
- **Explicitly outside:** HW video decode; replacing wasmi before copy removal + benchmark;
  FilmCraft (not read); Roto SAM2 Vulkan-vs-DX12 (not compositor-cache).
- **Process proposals:** evidence rule (code comment naming spec item + source); first PR
  S0+S1+S2+S6, later PRs per item (file/test table in comment 3); don't reimplement others' open
  fixes (#4180, #4119, #4135, #3066, #3144, #3027); PR description lists every #4226 row affected
  with before/after; S2 builds on or supersedes #3339 and says which.

### Steal-list with measured gains in source projects (not EffectCraft predictions)
AE collapse+caching+MFR+Speculative Preview; Olive node+input hash frame cache; Graphite
`memo.rs`; Natron ROD cache (90→3 min, 2^n evals) + cache-if-multiple-consumers; Blender pixel
pool (4K 6.0→7.9/11.5 fps Win), GPU texture pool, CoW buffers, no-sync-per-op (>10× complex
trees), pipelined frames (6.5→19 fps), fast Gaussian (10× CPU/2–4× GPU), velocity motion blur;
MLT no RGBA round-trip (8.5→34.3 fps 4K), slices (4.7–8.1× bit-identical); FFmpeg frame/slice
pools; Vello Arc gradient tables (1046→40 MiB), staging belt, band rendering; OpenImageIO native
format cache (halves 16-bit); Halide scheduling/fusion + autoscheduler (~2×), GPU scheduling
(1.7×), incremental Halide (proposal, unmeasured); Shantzis ROI; OpenFX ROI/tiles/render-scale;
TinyLFU, Checkmate store-vs-recompute, GreedyDual-Size, LHD (8× less space), SIEVE, S3-FIFO,
ARC; Manim hash-bytes (811.6→49.1 ms + fixed stale hits); darktable chained hash; Typst comemo +
memoised pure wasmi plugins; salsa durability (~300 ms/edit); Flutter cache-after-3-frames;
ThorVG dirty-region lists; VapourSynth self-sizing caches; Remotion free-RAM budget; libvips
demand regions (0.57 s/94 MB vs 4.41 s/1500 MB); Gyroflow native texture import; Bevy async
pooled readback; libopenshot fill-ahead-only; allocator swaps (uv 1.149 s→552.6 ms);
wasmi 0.32 register machine (CoreMark 657→1457).
- **Lumit (GPL-3.0):** 128-bit blake3 evaluated-value keys, no invalidation step (undo warm,
  rename free), key budget ≤1 ms/2000 clips (CI 0.047 ms), precomp key folded into parent, one
  route → 5 uses render once, per-effect chained cache, committed-only fills, cost eviction with
  pinning, VRAM→RAM→disk LZ4 tiers, f16 + one command buffer/frame + shared GPU handle display,
  back-pressure 2 frames/2 precomp batches/4 GPU submissions, one budget ledger + degradation
  ladder, epoch cancel ~every 10 ms, motion blur = transform-only per sample + running sum.
  Measured: export 4K60 ~6→~42 fps identical output; kept shape/text rasters 20.8→0.49 ms /
  8.6→0.51 ms; 2-in-flight 17.4→1.0 GB WS, 11.2→3.0 GB VRAM; 4 submissions 8.3→5.0 GB,
  226→176 s; flush keyless precomps 7.0→2.9 GB VRAM; one budget stops 1 GB→10–12 GB;
  expression engine built once 370 µs→1.08 µs.
- **powermove (AGPL-3.0, macOS/AS only):** no general cache yet; revision-counter draw reuse,
  frame prefix (GPU copy after N unchanged draws), comp twins, per-frame disk keys by layers the
  frame reads (+½ shutter, whole-doc fallback), zoom/pan-stable surface, rgba16float + SDR
  Rgba8Unorm source, target pool, weighted governor (budget halves on pressure), quick+settle
  two-stage frame, adaptive resolution hysteresis, child-process export queue-of-one, deterministic
  work-count CI ratchets. Measured: export staging 1.99 GB→16.9 MB, 23.3–23.8→15.0–15.7 ms/frame;
  circulating buffers heap 4.32→0.44 GB/120 frames; drag 1/500 layers 5.26→1.75 ms; bind groups
  98→4/frame; disk frame 3.9 vs 16.6 MB raw, ~14 ms load; long-GOP sequential decode
  135.7→10.8–13.1 s/10 s. Own bad number: heavy-load export 50.23 s vs 4.56 s old, unexplained.
  CPU profile: 500-layer compose 85% planning, memcmp 28%, malloc/free 13%.

## 2. Every measured result in the issue

**EffectCraft itself (only these):**
- Kinahan (`Kinahan 9x16`, 1080×1920, 30 fps, 62 s, CPU renderer, Best/Full, MB+frame-blend,
  PNG slices of 30 frames, SHA-256 per frame, peak WS+private sampled 4×/s):
  - Range A 10–11 s (animated 3D precomp, drawn once): before 135.6/175.1/175.5/170.2 s,
    after #4303 132.4/143.1/171.4 s; median 172.7→143.1 s. **Overlapping runs, no clear gain.**
  - Range B 44.5–45.5 s (static cards): before 129.8/102.2/98.7, after 100.2/101.4/99.0;
    median 102.2→100.2 s (**2%, within noise**).
  - Pixels byte-identical every frame both ranges; memory unchanged; two before-runs matched
    byte-for-byte (deterministic render, hash check valid).
  - Earlier −21% on older base no longer holds (main picked up other speed work).
  - S2 works: 2.9 reused nested comps/frame on P08, each static card rendered once — but cheap.
  - 113 precomp layers: 99 collapsed, 11 animated beats, 3 flattened static.
  - Key-build ~3 ms of a 3–6 s frame after S1 counters.
  - Allocation 130–211 MB/frame (counters).
  - Machine bias: other apps 20–35% CPU; same binary/frames 135.6–175.5 s (30% spread) >
    differences measured → **no speed figure qualifies**; pixel identity + counters do hold.
  - P08 diagnostic, 3 frames: with FilmMatch WASM 44.5–45.2 s vs without 2.9–7.8 s,
    **byte-identical**; FilmMatch full-frame adjustment layer fully covered by P08–P10,
    >85% of frame time unseen, ~13 s/frame.
- User/Discord reports (paraphrased, unverified): 20 s comp ≈3 h estimate; Kdenlive CPU ~10×
  faster; 24 s 4K60 20 min vs 92 s Resolve; 7 min video 20 min GPU idle; frame 300→15,000 ms
  after a change; RAM 7→34 GB editing 30 s comp; export crash at 21 s (GPU 1 frame/4 GB →
  Auto switched to software, 16 frames × ~1.4 GB ≈22.4 GB); PSD 773 GB disk reads; GPU 6.6 GB
  uploaded/frame (#3731); CLI ~3.5× slower than GUI (#3706); 90 min/50 s 1080p (#2240);
  FilmCraft 1 h 1080p = 3 h (separate codebase, not read).
- Cited-project numbers: §1 steal-list. Explicitly **no EffectCraft speedup claimed** anywhere.
- Not-found (no number exists): AE precomp key/eviction/allocator/MFR admission; f16-vs-f32
  compositor measurement or repeated-half error paper; wasmi→Wasmtime switch before/after;
  wasmi 2.x benchmark; rayon back-pressure numbers; SIMD alpha-blending / WebRender picture
  cache / wgpu async-readback papers; powermove-vs-AE method; Lumit pipeline docs; competitor
  WASM host; public EffectCraft speed discussion; cause of post-0.25.1 regression (#4171);
  FilmCraft render path; editor-workload eviction evidence.

## 3. Stack status: done / left / paused

Draft stack (all pixel-identical by tests; **no timing claimed**):
| PR | Item | State 2026-12-28 (gh) |
|---|---|---|
| #4303 | S0,S1,S2,S6 counters/128-bit memoised keys/precomp cache+wait/byte admission | OPEN draft |
| #4305 | hidden-layer skip (CPU) | **CLOSED unmerged** |
| #4306 | S3 plugin skip + effect-prefix | OPEN draft |
| #4307 | S4 cost eviction | OPEN draft |
| #4308 | S5 part: CoW buffers (linear blending copied every plain layer/frame) | OPEN draft |
| #4309 | S11 part: WASM frames in place (−1×33 MB alloc, −2 copies/call) | OPEN draft |
| #4310 | S6: WASM pool cap 2 idle (~100 MB/instance at 1080×1920 before), plugin memo + GOP windows (≤384 MB/movie, halve on accountant request) under budget | OPEN draft |
| #4311 | S8 expanded issue (Classic 3D) | OPEN issue |
| #4312 | S6 rest: GIF/WebP, sampleImage, roto under budget (GPU pools excluded — VRAM not budgeted) | OPEN draft |
| #4313 | S10 one decoded entry plain+masked | **CLOSED unmerged; 1 media test failing, maybe from #4305, unconfirmed vs stack base** |
| #4314 | S8.A Adv3D shadow maps once/samples | **CLOSED unmerged** |
| #4315 | S7 no readback blank canvas + GPU hidden skip | **CLOSED unmerged; GPU tests unverified (access violation on test machine)** |
| branch `perf/preview-cancel-4301` `b08ed040`, no PR | S9 preview cancel at next layer | render lib tests 494 pass; ui-egui tests cut off (disk full) |

Others' PRs the issue depends on, still open 2026-12-28: #3339 (precomp memo/frame, ready),
#4180 (camera once/frame, ready; claimed 3→24 fps), #4119 (wasmtime draft), #4135 (GPU ROI, ready).
Merged before issue: #3336 GPU 2.6×, #3737, #3301 one RAM budget, #3355, #2988, #2795 dirty
spans, #4196 decoder-reset fix.

**Left / next (issue's own order):** S8.0 measure one Kinahan frame (gate for everything);
find where 3–6 s/frame goes (S0 + per-layer/effect timings); S3, S8, S5, S7, then S4/S9–S12;
S5 rest (pool needs allocator zeroed-page measurement; f16 needs tolerance proof + decision to
accept non-identical output); S6 rest (GPU pools/VRAM budgeting); S9 rest (scale reuse, ui-egui);
S10 rest (in-order requests; read-ahead via per-source queue); S12 (bit-exact SIMD unprovable
without benchmarks; target-cpu = maintainer release decision); fix #4313 test; run GPU tests on
working machine; repeat benchmarks quiet machine or ≥5 runs / full render before any number.
Paused at safe point 2026-11-30 22:12 UTC; issue untouched since.

## 4. Assumptions that may now be stale

- **Base/version:** read at v0.26.0 `3e98b237`, known-issues at 0.25.1; upstream is now
  0.27.x-era and our fork has a month of factory work — every line number, budget figure
  (1 GiB layer cache, 3 GiB RAM preview, 2×512 MiB export, 256 MiB GPU pool, 1.5 GiB upload),
  dependency version (wgpu 30.0.1, rayon 1.12, wasmi 2.0.0, egui fork, craft-video 0.1.0) and
  "already merged/open" list needs re-verification. The issue itself proved this: −21% evaporated
  because main moved during one day.
- **"S2 is P0"** — refuted for collapsed-heavy real projects (99/113); S2 only helps flattened
  static/animated-reused precomps. Generalising Kinahan's ratio to all projects is also unproven
  (one project, one machine, CPU renderer only).
- **"Keys are a cost"** — after S1, 3 ms/3–6 s frame; S1's value is identity/reuse enablement,
  not key speed. Pre-S1 key cost was never isolated on a quiet machine.
- **"Export uncapped"** — already partly capped then (`EFFECTCRAFT_CPU_INFLIGHT`, Auto cap,
  #1763/#3458/#4167); S6 narrowed accordingly. Our fork added admission machinery since.
- **"No allocator / no pool"** — fork now has mimalloc in Cargo.toml (see §5); pool claim
  unverified at `be9eac2`.
- **Others' PRs as foundations** (#3339/#4180/#4119/#4135, puppet #3066/#3144/#3986, #3027) —
  all still open a month later; plan cannot assume they land. Four stack PRs closed unmerged
  since (possibly bulk cleanup — check before reviving; do not assume author abandoned).
- **Competitor state:** Lumit/powermove read source-only at pinned Nov commits, nothing built/run;
  powermove macOS/AS-only, AGPL; Lumit GPL — mechanisms stealable, code not. Their numbers are
  author-measured, some methodless (powermove vs AE).
- **WASM numbers:** Stitch CoreMark table is not image kernels; wasmi 2.0 removed a 5–10% SIMD
  cell penalty and is unbenchmarked vs JIT; no switch before/after exists anywhere.
- **f16:** lossy, changes pixels; issue's own gate (byte-identical) forbids it without a new
  tolerance decision. Same tension for velocity blur (preview-only) and any byte-changing win.
- **HW decode/encode absence:** issue scopes HW out (`unsafe_code="forbid"`); our fork's whole
  HW-choice/export-linker direction postdates it — issue says nothing about encode, mux, splice,
  reuse-of-exported-parts, or quality-matched HW. Biggest coverage gap vs our system.
- **Preview/export share:** issue treats preview lanes, RAM cache, export caches as separate
  stores with separate keys; export re-renders despite fully cached preview (user report) is
  noted but no unified preview→export reuse design is proposed.
- **Discord evidence:** Oct–Nov paraphrases, no names/projects/hardware; regression cause
  (#4171) explicitly not located. Public-discussion search found almost nothing.

## 5. Cross-checks vs current code (read-only, 2026-12-28)

Local `10wh/all` = `6af25e988689` (fork remote `be9eac266aef` — recheck there):
1. **Precomp key still `None` in general path — HOLDS.** `cache.rs:1385-1388`:
   `LayerSource::Comp => match sources { Sources::Nested(picture) => picture.hash, _ => return None }`.
   But fork added a nested path: `pipeline.rs:1745` `kept_for_job(nested_buf_key(...), nested_buf)`
   — partial S2-like reuse exists in fork, scope/single-flight unverified. Upstream #3339 still open.
2. **Debug-format keys — HOLDS.** `cache.rs:966` `KeyHasher(u64)` FNV, `hash_debug` at :997,
   dozens of call sites (:1115-1524); 128-bit `Hash128` only in `cache/across.rs` disk path.
   No blake3 keying in render cache. S1 not done in fork.
3. **f32 everywhere — HOLDS, allocator stale.** `raster/src/lib.rs:33` `pub type Px = [f32;4]`;
   `gpu/src/context.rs:110` `FORMAT = Rgba32Float`. But `Cargo.toml:16` now has mimalloc —
   issue's "no global allocator" is stale for fork (whether wired as `#[global_allocator]`
   everywhere unverified). No `BufferPool` hit in checked files.
4. **Uncapped export branch — HOLDS with machinery around it.** `export/src/pipeline.rs:306`
   uncapped `into_par_iter().collect()` still exists; :216-290 `EFFECTCRAFT_CPU_INFLIGHT`
   (None = no cap when unset), `Inflight{gpu:cap, cpu:None}` at :290; extensive admission/
   pressure code added by fork (:840-6530). S6's byte-admission-by-default not proven.
5. **wasmi interpreter — HOLDS.** `Cargo.toml:98` wasmi 2 portable-dispatch; `plugin/src/wasm.rs:1,5`
   wasmi-backed. Wasmtime only in open draft #4119. Hidden-layer skip: fork has related
   opaque-cover machinery (`gpu/src/yuv/surface/composite.rs:1437` opaque movie cover proof,
   `render/src/cache/damage.rs:281`, `cache/prefix.rs:375`) — likely we-do-better/partial,
   equivalence to #4305 unverified.

## 6. What to take into the master plan (tentacle view)

- Take S0 counters + byte-identical/counter-based judging wholesale; it is the proof system our
  factory lacked (compile unknown, modelled claims). Adopt Kinahan-style slices + quiet-machine
  rule, plus our quality-matched HW gates where bytes legitimately change.
- Take identity (S1) as shared substrate for precomp/effect/plugin/export-linker reuse — but
  sell it as reuse enablement, not key speed; combine revision counters + content hash.
- Re-rank by measured production cost: hidden/occluded work skip, Classic 3D + collapsed
  precomps (S8.0→S8.2/S8.4), WASM plugin cost (S3 skip + S11 copies + #4119 benchmark),
  allocation/pool/CoW (S5), governor/admission (S6) — ahead of flattened-precomp S2.
- Revive-or-replace decision needed on closed #4305/#4313/#4314/#4315 and open drafts
  #4303/#4306–#4310/#4312 (rebase cost after a month vs reimplement in fork system); same for
  depending on #3339/#4180/#4119/#4135.
- Fill issue's gaps: encode/HW-choice/splice/export-reuse, preview→export cache sharing,
  VRAM budgeting, f16 tolerance decision, target-cpu release decision, FilmCraft/shared-libs
  applicability, regression hunt (#4171) via S0 counter ratchets in CI.
