# Issue #4301 Integration Plan — Product, Proof, and Rollout (Gemini/Neon 2)

**Date:** 2026-12-28 17:45 IST · **Mode:** PLAN ONLY (read-only research; no source edits, builds, PRs, or GitHub comments)  
**Lane:** Gemini/Neon 2 — User pains, measurement corpus & gates, rollout/flag strategy, upstream proposal shape, risks, deliberate non-goals, Arnav/Fred decisions  
**Refs checked:**
- Upstream issue `#4301` (`storytold/effectcraft`, filed 2026-11-30 @ `3e98b237`, v0.26.0) — snapshot at [issue-4301.md](file:///home/hatch/workspace/effectcraft-10wh/plan-4301-1745/issue-4301.md)
- Live upstream state verified read-only via `gh` on 2026-12-28: `main` @ `b2af70654a` (`v0.27.0-nightly.20261228`)
- Fork `arnav-hiwarkar/effectcraft` `fork/10wh/all` @ `be9eac266aef` (note: local `10wh/all` worktree ref in `~/workspace/effectcraft-10wh-repo` is at `6af25e988`; uncompiled local batch 4 is `lead/r0056-b4` @ `3a922f5d7`; held drafts are `#177`, `#178`, `#183`; CI workflows disabled manually)
- Local evidence: [EXECUTION-PLAN.md](file:///home/hatch/workspace/effectcraft-10wh/EXECUTION-PLAN.md), [QUALITY-GATE.md](file:///home/hatch/workspace/effectcraft-10wh/QUALITY-GATE.md), [HYPOTHESIS-TRACKER.md](file:///home/hatch/workspace/effectcraft-10wh/HYPOTHESIS-TRACKER.md), [research-astra-slow-cold-1228.md](file:///home/hatch/workspace/effectcraft-10wh/research-astra-slow-cold-1228.md), [research-astra-slow-reuse-1228.md](file:///home/hatch/workspace/effectcraft-10wh/research-astra-slow-reuse-1228.md), [research-correctness-gates.md](file:///home/hatch/workspace/effectcraft-10wh/research-correctness-gates.md), [research-hw-gpu-choice-2311.md](file:///home/hatch/workspace/effectcraft-10wh/research-hw-gpu-choice-2311.md), [research-reuse-hw-default-2232.md](file:///home/hatch/workspace/effectcraft-10wh/research-reuse-hw-default-2232.md), [research-astra-why-no-10x-2309.md](file:///home/hatch/workspace/effectcraft-10wh/research-astra-why-no-10x-2309.md), [research-astra-reuse-2309.md](file:///home/hatch/workspace/effectcraft-10wh/research-astra-reuse-2309.md), [research-astra-hw-gpu-media-2309.md](file:///home/hatch/workspace/effectcraft-10wh/research-astra-hw-gpu-media-2309.md), [research-system-resources-2313.md](file:///home/hatch/workspace/effectcraft-10wh/research-system-resources-2313.md), [research-neon-pipeline-2314.md](file:///home/hatch/workspace/effectcraft-10wh/research-neon-pipeline-2314.md), [research-debate-anti-2354.md](file:///home/hatch/workspace/effectcraft-10wh/research-debate-anti-2354.md), [research-debate-alt-2354.md](file:///home/hatch/workspace/effectcraft-10wh/research-debate-alt-2354.md).

**Evidence labels used throughout:**
- **`[MEASURED]`**: Measured inside EffectCraft with named baseline/regime/limitations (historical runs predate `be9eac266aef` unless noted; no new timings were executed in this plan).
- **`[MODELLED]`**: Arithmetic bound, simulation, or external-project/vendor measurement (ranking and ceiling only, never a product speedup claim).
- **`[UNMEASURED]`**: Code-only, design proposal, or hypothesis without whole-export timing.

---

## 0. Executive Summary & Live-Upstream Reality Check

**The single biggest product insight from integrating `#4301` with our 10WH work:** our fork spent nearly all its effort optimising synthetic/2D **export throughput** (`title`, `grid`, `cards4k`, `demo`), while `#4301` documents what real ArtCraft Discord users actually scream about — **3-hour exports on real Classic 3D + collapsed-precomp + WASM-plug-in timelines (Kinahan), 7→34 GB RAM leaks/OOM crashes, laggy interactive preview, and single-core interpreted WASM plug-ins** (`issue-4301.md` §1, Round 2 §2.1, `#4311`). Conversely, `#4301` completely misses **codec/encoder speed, hardware encoding with quality parity, cut-anchored revision reuse, passthrough, export credit/admission receipts, and multi-binary BD-rate measurement**. Neither plan alone solves the product.

**Honest "hidden big win" check:**
- **No hidden universal cold 10× exists** (`EXECUTION-PLAN.md` §1.1; `research-astra-why-no-10x-2309.md` §1 `[MODELLED]`): dense demo CPU profile caps free encoder at `1.72×` and free compositor at `1.59×` (both free `4.76×`, `HYPOTHESIS-TRACKER.md` K18).
- **The *real* hidden product win we missed** is on **user-reported complex timelines**, not our PNG race: on Kinahan (`issue-4301.md` "Why the P08 range did not speed up" `[MEASURED]` work-counter/diagnostic), the FilmMatch WASM plug-in ran unseen beneath an opaque full-frame layer (`44.5–45.2 s` with plug-in vs `2.9–7.8 s` without, byte-identical — **>85% of frame time** wasted on invisible work), and Classic 3D + collapsed precomps (99/113 precomps in Kinahan) bypassed the precomp cache entirely. Eliminating wasted work on real 3D/plug-in/occluded user comps + compiling WASM (`#4119`/`#5808`) is the largest *unaddressed user-pain multiplier* in our whole plan — though it is **`[UNMEASURED]`** on our fork and NOT a substitute for encoder/reuse wins on footage/delivery comps.
- **The only >10× export regime with a viable proof path** remains **revision/repeat export** (`36.9×` unchanged `[MEASURED]`-held, 7/15 wrong frames; `~30×` planning `[MODELLED]`) starting with the lowest-risk slice (**`H67` audio-only soundtrack replacement over a verified whole video stream**, `research-astra-slow-reuse-1228.md`), gated strictly on `H05` correctness and `H07` eligibility.

### Live Upstream Verification (4 Weeks After `#4301` Filing)

`#4301` is 28 days old (`3e98b237` → `b2af70654a`). Do **not** treat its PR status table as current:

| Upstream Item | Status on 2026-12-28 (`gh` verified) | Implication for Integration |
|---|---|---|
| `#4303` (S0/S1/S2/S6), `#4306` (S3), `#4307` (S4), `#4308` (S5 CoW), `#4309` (S11 in-place WASM), `#4310` & `#4312` (S6 remaining stores) | **OPEN** (paused, stale vs `b2af70654a`) | Reference implementations only; do not assume merged. Coordinate before sending overlapping upstream proposals. |
| `#4305` (hidden layer), `#4313` (S10 shared decode), `#4314` (S8.A Adv3D shadows), `#4315` (S7 blank readback + GPU skip) | **CLOSED** (2026-12-25 automated cleanup: conflicting/paused/failing test/GPU crash) | Unclaimed/abandoned gaps upstream. `#4313` had a failing media test; `#4314`/`#4315` GPU tests crashed — never port blindly. |
| `#4311` (Classic 3D & collapsed precomps S8.0–S8.A) | **OPEN** (tracking issue) | Missing completely from our fork plans. S8.0 timer breakdown is a prerequisite before optimising Classic 3D. |
| `#4824` (retain costly layers during cache scans, Dec 12), `#4785` (8-bit reduced-res movie cache + stop redundant read-ahead threads, Dec 11), `#3066` (Puppet mesh, Dec 1), `#4196` (shared decoders across in-flight frames, Nov 28), `#3301`, `#3737`, `#3724` | **MERGED** | Already on upstream `main` (`#4301` partly obsolete here). Verify whether our fork `be9eac266aef` has `#4824` and `#4785` before redoing. |
| `#4119` (wasmtime + multi-core `ec_render_rows`), `#5807` (WASM timing/pixel compare, Dec 27), `#5808` (compile WASM on demand w/ pixel checks, Dec 28) | **OPEN** | Active upstream work on plug-in JIT — **do not build a competing WASM runtime**. Propose benchmark/copy-free ABI/cancellation only. |
| `#4180` (camera once/frame), `#4135` (GPU ROI), `#3027` (CLI headless memory prefs), `#3339` (per-frame precomp memo), `#5160` (cap export layer cache at 1/16 RAM), `#5158` (skip GPU-resident stack when first effect is CPU), `#5745` (render queue thread limit) | **OPEN** | Check overlap before proposing upstream PRs in memory/exporting. |
| `#3144` (Puppet overlay off UI thread) | **CLOSED** | Not merged; check `#2516` separately if UI responsiveness matters. |

---

## 1. Status Classification Matrix: `#4301` vs `10wh/all @ be9eac266aef`

Explicitly separating what is **already done / partially done / thought-but-not-done / missed entirely / obsolete-or-wrong in `#4301` / we-do-better**:

| Category | Item | Evidence / Citation | Label |
|---|---|---|---|
| **Already done (upstream)** | Shared decoders across in-flight frames (`#4196`), single RAM budget foundation (`#3301`), export timing log (`#3724`), GPU large-layer win (`#3737`), 8-bit reduced-res movie cache (`#4785`), costly-layer scan retention (`#4824`) | `gh` verified 2026-12-28; `issue-4301.md` `#4226` table | `[MEASURED]` upstream (some unverified on `be9eac266aef`) |
| **Partially done (fork)** | Export credit admission + receipts (`crates/export/src/admission.rs`, `credits.rs`), exact-feature switch (`crates/export/src/switch.rs`), external HW contract whole-or-refuse (`crates/export/src/hardware.rs`), `MemoryHolder` on `LayerCache`/`DiskCache`/`pool`/`exr_planes`/`reuse`/`matte_cache`, PNG census (`EFFECTCRAFT_PNG_CENSUS`), `Rgba16Float` in Adv3D (`crates/gpu/src/adv3d.rs:35`) | `git grep` / `git show` @ `be9eac266aef` | `[UNMEASURED]` at head (`be9eac266aef` predated by older runs) |
| **Partially done (fork, code-only/held)** | Draw-less skips (matte+blur, track matte, Screen, mblur, adjustments, empty precomp, hidden blur), tile-damage mask (`H11`), fused sink (`H28`), cut-anchored reuse (`H06`, `#177`/`#178` held drafts), HW calibration range (`#183` held draft), batch 4 (`lead/r0056-b4` @ `3a922f5d7` uncompiled) | `HYPOTHESIS-TRACKER.md` H10/H11/H19/H28/H32/H33/H57; `OVERHAUL.md` tail | `[UNMEASURED]` / `[CODE-ONLY]` |
| **Thought-but-not-done (ours)** | Four-binary gate (`H01`), residual PNG census (`H02`), full stage/resource ledger (`H03`), allocator contract (`H04`), `H05` 512-history mutation fuzz, `H07` 500-trace eligibility replay, `H08` passthrough + smart-cut, `H09` decoder-cursor bank census, `H13` single FFmpeg pipe port, `H14` BD-rate oracle, `H15`/`H16` HW buy-back + Auto/HW/SW selector on real silicon, `H18` ProRes temporal slice reuse, `H23` occupancy sweep, `H62`/`H63` CAS fault/TOCTOU, `H67` audio-only soundtrack swap, `H72` Main10 reference check, `H90` player seek matrix | `EXECUTION-PLAN.md` §4; `HYPOTHESIS-TRACKER.md`; `research-astra-slow-cold-1228.md`; `research-astra-slow-reuse-1228.md` | `[UNMEASURED]` (some synthetic/external anchors `[MEASURED]`/`[MODELLED]`) |
| **Missed entirely (by our fork)** | **1.** Classic 3D + collapsed precomps (`#4311`, S8.0–S8.5: 99/113 Kinahan precomps); **2.** Unregistered RAM stores in `Accountant` (`craft_source.rs:75` 384 MiB/source, `gif_anim.rs:20` 1 GiB/file, `roto.rs:228` 768 MiB, `sample.rs` 32 images/thread, WASM instance pool); **3.** Interactive preview latency: render epoch/mid-render cancel (`frames.rs:2390` checks cancel only after return!), inactive-tab cancellation (`#4185`), zoom-stable surface, idle settle, structural sharing on edit; **4.** WASM ABI copy elimination (`wasm.rs:180-267`, `effects/src/plugin.rs:280` `on_grid` clones) + plug-in memoization (`S3`, respecting `#1996` time-dependence); **5.** `KeyHasher` `format!("{:?}")` FNV-64 (`cache.rs:966-997`) + `LayerSource::Comp` cache gap (`cache.rs:1383-1386`) + `map_frames_while` uncapped `into_par_iter` (`export/src/pipeline.rs:306`); **6.** Real-world production project in corpus (multi-precomp 3D + WASM FX like Kinahan); **7.** Desktop viewer display readback elimination (`S7`) | `issue-4301.md` §1–§5, `#4311`; verified @ `be9eac266aef` | `[UNMEASURED]` (Kinahan FilmMatch diagnostic `[MEASURED]` upstream) |
| **Missed entirely (by `#4301`)** | **1.** Codec/encoder speed (`patches/craft-libs-all.patch`: HEVC `3.5–6.2×`, AV1 `3.2×`, H.264 `2.9×`, ProRes `4.5×`); **2.** HW encode with Auto/HW/SW × Intent + BD-rate parity + probe-by-encoding (`H15`/`H16`); **3.** Cut-anchored closed-GOP revision reuse (`H06`), audio-only swap (`H67`), passthrough (`H08`), occupancy invariance (`H23`), TOCTOU (`H63`); **4.** Quality-matched measurement (`G2` BD-rate, chroma, alpha, worst-frame, `G3` metadata/10-bit truth, `G4` odd/alpha matrix, `G5` atomic overwrite/cancel data-loss safety); **5.** Fused NV12/P010 sink (`H28`); **6.** Global allocator (`mimalloc` vs arena `H04`); **7.** Export credit/backpressure receipts (`admission.rs`/`credits.rs`); **8.** Licence/helper sidecar boundary | `EXECUTION-PLAN.md` §1–§13; `research-correctness-gates.md`; `research-hw-gpu-choice-2311.md` | Mix (see §3–§4) |
| **Obsolete or wrong in `#4301`** | **1.** Framing "precomps never cached" as main 3-hour-export cause — refuted by its own Kinahan measurement (99/113 collapsed, S2 saved only 2% noise; FilmMatch unseen = >85%!); **2.** Original S8 scoped to Advanced 3D only (amended in `#4311`); **3.** Treating `cargo` read-ahead pool move (`S10`) as safe — reverted due to `#4074` rayon lock deadlock; **4.** Claiming `map_frames_while` is always uncapped & `Accountant` has no new holders (partially superseded by `#1763`/`#3458`, `#4785`, `#4824`, and our `admission.rs`); **5.** Pausing/dropping `S12` SIMD & build flags without separating safe runtime-dispatch from `target-cpu` release flag; **6.** Assuming `unsafe_code = "forbid"` forever blocks HW decode/encode — true for pure-Rust in-process crates, **wrong** for out-of-process helper sidecars (`helpers/videotoolbox`, `helpers/craft-hwencode`, FFmpeg pipe); **7.** S1–S4 relying on single `Debug` removal saving huge wall (S0 showed key-build was ~3 ms of a 3–6 s frame on Kinahan — still good hygiene, NOT a 10× lever); **8.** Assuming byte-identical output is the only valid correctness gate (blocks codec/HW/10-bit bug fixes!) | `issue-4301.md` Round 2 comments (20:07, 21:23, 21:37, 22:12); `research-correctness-gates.md` §0 | Verified |
| **We do better** | **1.** Honest regime separation (3 races: PNG / matched-quality video / conditional reuse) & `measured`/`modelled`/`unmeasured` discipline; **2.** `QUALITY-GATE.md` numeric kill criteria + eject/revert rules; **3.** `G1`–`G6` correctness gates (recon match, BD-rate, metadata/10-bit truth, atomic cancel/overwrite); **4.** Out-of-process HW/helper isolation respecting `unsafe_code = "forbid"` in core; **5.** `H05`/`H22`/`H23`/`H62`/`H63`/`H90` reuse correctness architecture (far beyond `#4301` S1/S2); **6.** Credit-gated export admission + explicit receipts (`admission.rs`, `credits.rs`, `hardware.rs`); **7.** Existing `bench/` automation harness (16+ scripts + tests) | `QUALITY-GATE.md`; `research-correctness-gates.md`; `bench/` @ `be9eac266aef` | Architecture/process verified |

---

## 2. User-Pain → System-Piece Mapping

Every system piece must answer *who benefits, doing what, in which regime* (`QUALITY-GATE.md` user-value test). Items that solve no named pain are cut or parked.

| User Pain (Source: Discord `#effectcraft` / `#4226` / `issue-4301.md` §1 & R2 §2.1) | Root Cause(s) | System Piece(s) Fixing It | Regime & Expected Impact | Current Status |
|---|---|---|---|---|
| **Export hours** ("20 s comp estimated 3 hrs", "24 s 4K60 = 20 min vs 92 s Resolve", "7 min = 20 min GPU idle") | (a) Unseen/occluded heavy effects & WASM plug-ins; (b) Slow stock pure-Rust video encoders; (c) CPU/GPU readback ping-pong (`#3731`, `#3706`); (d) Classic 3D + motion blur rebuilds (`#4311`); (e) Serial render/encode/uncapped contention; (f) Repeated re-export of edited timelines | Occlusion cull (`#4305` concept / `H19`/`H10`), compiled WASM (`#4119`/`#5808`), patched/helper SW encoders (`H13`/`H14`/`H26`/`H27`), Auto HW calibrated (`H15`/`H16`), Classic 3D S8.0–S8.5 (`#4311`), GPU residency (`S7`/`#5158`/`H28`), credit-bounded overlap (`H17`), revision reuse (`H67`→`H06`), cuts passthrough (`H08`) | Cold graded/FX: `2.5–4.5×` `[MODELLED]`; patched video: `2.9–6.2×` `[MEASURED]` (bench only); PNG title/grid: `5.92×` `[MEASURED]`; revision: `~30×` planning `[MODELLED]` (`36.9×` held); cuts: `12–25×` `[MODELLED]` (`10.9–15.5×` @ 1.59% elig. `[MEASURED]` ext.) | Fragmented; needs S8.0 + `H01` + `H03` before claiming |
| **Memory spikes & OOM crashes** ("RAM 7 GB → 34 GB", "export crash at 21 s: 16×1.4 GB ≈ 22.4 GB", "crash even at quarter res w/ 10 GB cache", `#4298`, `#897`, `#1215`, `#4079`) | (a) Uncapped `into_par_iter` in `map_frames_while` (`pipeline.rs:306`); (b) 5 unregistered CPU stores (`craft_source.rs:75`, `gif_anim.rs:20`, `roto.rs:228`, `sample.rs`, WASM pool); (c) Unbudgeted GPU pools (`context.rs`); (d) Full f32 RGBA 16 B/px buffers, no CPU pool, cache-hit clones; (e) Preview holds 64 project `Arc` snapshots | Byte-admission export queue (`S6` unified with `credits.rs`/`admission.rs`), register all stores as `MemoryHolder`s (`#4310`/`#4312`), GPU VRAM budget tracking (`#4079`), CoW buffers (`#4308`) + buffer pool + f16 storage opt-in (`S5`), `Arc`-free preview keys (`S1`), demo memory work (`3876→1121 MB` `[MEASURED]`) | Crash prevention & bounded peak RSS across all exports/editing (target: RSS ≤ user budget, never 16×1.4 GB blowout) | Partial (`credits.rs` exists; 5 stores still unregistered @ `be9eac266aef`) |
| **Preview lag & stalled playback** ("lags more than AE with native FX", "stalls while caching frames on RTX 4090", "inactive tabs keep caching `#4185`", "Stop does nothing", "long-GOP MP4 instant lag machine `#3710`", "3D layer lag `#4179`") | (a) Superseded renders only checked after return (`frames.rs:2390`); (b) Inactive tab jobs not dropped (`#4185`); (c) Adaptive scale re-keys every layer (`cache.rs:934`); (d) `Debug`-formatted keys + uncached precomps/effect prefixes (`S1`/`S2`/`S3`); (e) Per-layer camera eval (`#4180`) & Classic 3D DoF/MB (`#4311`); (f) Long-GOP seeks & read-ahead churn (`#4196` merged, `#4785` merged); (g) Desktop viewer GPU readback (`S7`); (h) Project clone on edit (8–20 ms @ 5k layers) | Epoch mid-render cancel (branch `perf/preview-cancel-4301`), inactive-tab drop (`S9`), zoom/scale-stable surface + idle settle (`S9`), `#4180` camera hoist, S8.0–S8.5 Classic 3D, `S1`/`S2`/`S3` byte keys + precomp cache + effect-prefix memo, `H09` decoder-cursor bank (if seek census >1.3×), `S7` shared-texture viewer display, structural sharing (`S9.5`) | Interactive time-to-first-pixel & scrub fps (separate metric from export wall!) | Mostly `[UNMEASURED]` / NOT in fork scope yet |
| **Plug-in lag** ("third-party glow makes export take ages", "FilmMatch = 13 s/frame in wasmi", `#3206`, `#1996`) | (a) `wasmi` interpreter single-core (`Cargo.toml:98`); (b) 5+ full-frame copies per call (`wasm.rs:180-267`, `effects/src/plugin.rs:280` `on_grid` clone, fallback clone); (c) Unchanged calls re-run every frame; (d) Unseen plug-ins execute under opaque layers; (e) Uncapped idle instances (~100 MB each @ 1080×1920) | In-place WASM memory reads/writes (`#4309`), plug-in call memoization respecting `#1996` time-dependence (`#4306` / `S3`), hidden-layer skip before effects (`H19`/`#4305`), cap idle instances (`#4310`), **coordinate with upstream `#4119`/`#5807`/`#5808` (wasmtime + multi-core)** | Massive on plug-in-heavy comps (Kinahan unseen FilmMatch = `>85%` of P08 `[MEASURED]` diagnostic; wasmtime speedup `[UNMEASURED]` on real plug-ins; Stitch CoreMark table `[MODELLED]` only) | Zero fork code; high-value upstream alignment |
| **Silent quality loss / wrong output / data loss** (10-bit = 26 grey levels, `#3833` colour matrix, VT −1.17..−4.59 dB, repeat 7/15 wrong frames, cancelled overwrite destroys previous file, silent SW fallback) | Single-QP tests, stock metadata mismatch, mixed rate-history splicing, missing atomic rename on GUI export, uncalibrated HW presets | `G1`–`G5` gates (`research-correctness-gates.md`), `H05`/`H22`/`H23`/`H62`/`H63` reuse proofs, `H16` Auto/HW/SW × Intent + probe-by-encoding + receipts, atomic temp+fsync+rename publish, `H72` Main10 reference check | Correctness & user trust — **blocking gate for all default-on speedups** | Partly specced; `G5` atomic GUI fix & `H72` open |

---

## 3. Cross-Check of `#4301`'s Measurement Approach & Improved Protocol

### What `#4301` Got Right (Keep)
1. **Real production project (`kinahan-true-crime.ecproj`)**, not just synthetic micro-comps — immediately exposed that 99/113 precomps were collapsed and FilmMatch WASM dominated (`issue-4301.md` 20:07 & "Why P08 did not speed up").
2. **Deterministic pixel verification** (SHA-256 of every frame vs pre-change render, verified deterministic across two before-runs first).
3. **Load-independent deterministic work counters (`S0`)** (buffers/bytes allocated, cache hits/misses, key-build time, nested comps rendered/reused, in-flight waits) — survived a busy desktop.
4. **Honest retraction** when the test machine had 20–35% background CPU load (135.6–175.5 s = 30% spread) — refused to claim fake speedups (`issue-4301.md` 20:23).
5. **No-reinvention discipline** — explicitly declined to duplicate `#4180`, `#4119`, `#4135`, `#3066`, `#3144`, `#3027`.

### What `#4301` Missed or Got Wrong (Fix)

| Flaw in `#4301`'s Protocol | Why It Breaks Decisions | Improvement in Unified Protocol |
|---|---|---|
| **1-second slices (30 frames) only** | Hides startup, mux/faststart, encoder lookahead/drain, long-GOP seeks, thermal throttling, and long-queue VRAM leaks (`#4079`). | Pair **fast diagnostic slices** (S0/S8.0 counters) with **full-clip exports** (e.g., 300 & 1,800 frames) and **10-min sustained laptop runs** (`research-system-resources-2313.md` §4). Always include launch → atomic final rename + `fsync`. |
| **PNG-only output** | Hides video encoding (42–68% of real exports `[MEASURED]`), chroma/range/metadata bugs, GOP/seam errors, rate-control quality loss, and HW encode parity. | Separate the **three output contracts** (`research-astra-why-no-10x-2309.md`): (1) PNG/EXR **EXACT**; (2) Video matched-quality **CD/QT** (4-point BD-rate, VMAF + p1, PSNR-Y/U/V, MS-SSIM, alpha, `G1`–`G4`); (3) Conditional/revision reuse (wall-from-last-edit + cold baseline). Never multiply across contracts. |
| **Warm-up run treats disk cache alike** | Measures warm-cache replay, not cold first export (and hides page-fault / allocator / first-decode storms). | Explicitly report **cold** (empty app caches, OS cache state labelled) vs **warm/iterative** (wall-from-last-edit, idle CPU-s accounted separately per `research-astra-reuse-2309.md` §5). |
| **One project (Kinahan) + CPU renderer only** | Over-weights Classic 3D + FilmMatch WASM; misses GPU-attached defaults (`#3731`), H.264/HEVC/AV1 footage, odd/10-bit/alpha, and silent-decline bugs (hidden-blur skip failed with GPU attached!). | Broad corpus ≥15–20 scenes including **default GPU + disk cache ON** alongside CPU-only, plus real user projects (`Kinahan` or anonymised equivalent, multi-scene PSD `#4036`, long-GOP camera edit). |
| **No ABBA pairing, no binary provenance, no CIs** | Back-to-back sequential runs drift with load/thermals; wrong-binary bug (`patches/craft-libs-all.patch` vs stock) corrupted our own historical headlines. | **Four-binary gate (`H01`)** on frozen SHA (`main`/`head` × `stock`/`patched`), SHA-256 assert on binary + patch + fixtures, **ABBA×5** alternating blocks, paired median ratios + block-bootstrap CIs, reject blocks with `>3%` steal, swap, or `>5%` control drift (`research-astra-slow-cold-1228.md`). |
| **No silent-decline / eligibility denominator** | Celebrates `S2` caching 2.9 static cards/frame without first asking what fraction of total wall those cards represented. | Mandatory **firing/decline + residual-avoidance census (`H02`/`H03`/`H10`)** and **500-trace reuse eligibility replay (`H07`)** *before* optimising. Every decline logs a reason string. |
| **No interactive-latency or memory-pressure benchmark** | Export wall time doesn't measure preview lag, edit-to-first-pixel, drag fps, cancel latency, or OOM under tight RAM caps. | Add dedicated **Interactive Suite** (edit→first changed pixel, renders completed-never-shown, drag fps, cancel-to-stop latency p95/p99, inactive-tab CPU usage) and **Tight-Memory Suite** (export under 2/4/8 GB simulated cap verifying bounded RSS & no OOM). |
| **No S8.0 stage split inside Classic 3D / plug-ins** | `#4301` burned 6 PRs (`#4303`–`#4310`) before discovering P08 was 85% unseen FilmMatch. | Promote **per-stage + per-layer + per-effect exclusive CPU & wall timers** (S0 + S8.0 + `H03`) to Task Zero. Overhead gate: `<2%` wall. |

---

## 4. Unified Measurement Corpus & Gates

### 4.1 Output-Contract Classes (`research-correctness-gates.md` §0)

| Class | Meaning | Gate Bar | Applies To |
|---|---|---|---|
| **`EXACT`** | Decoded pixels identical (file bytes may differ only for lossless metadata/mux order; PNG race keeps byte-identical baseline check) | Decoded-pixel SHA-256 equal (all planes incl. alpha). Deterministic 1-vs-4 threads. | PNG/EXR/TIFF stills, lossless, ProRes 4444-class, untouched reuse/passthrough frames |
| **`CD` (Correct-Different)** | Different bytes/pixels, same meaning & quality within budget | `G1` recon exact + `G2` BD-rate budget (`≥1.25× ⇒ ≤+1.0%` avg / `≤+3%` worst / `≤0.5 dB` worst-frame; `1.10–1.25× ⇒ ≤+0.5%`; `<1.10× ⇒ ≤0%`; **note:** HW Auto table in `research-hw-gpu-choice-2311.md` §4 & stricter `research-astra-hw-gpu-media-2309.md` §4 must be reconciled — see Decision D3) + `G3` metadata truth + `G4` matrix | Patched codecs, helpers, calibrated HW Balanced/Quality, true-10-bit bug fix, fused NV12/P010, log-shutter MB (admitted classes) |
| **`QT` (Quality-Trade)** | Knowingly worse BD-rate for speed | Opt-in labelled preset only (Draft/Fast) with measured cost shown in UI/receipt (up to `+10–25%` BD for `≥2×`). Never silent default. | Uncalibrated/starved HW, aggressive encoder flags (D/F/A/G subset; never H/M/B bloat) |
| **`NEVER`** | Lossy for lossless, dropped alpha, lying metadata/bit-depth, wrong duration, corrupted/overwritten target on cancel, wrong frames from cache, silent fallback/downgrade | **Immediate fail / eject** regardless of speed. | All paths |

### 4.2 Corpus Design (Never Pool Across Regimes or Codecs)

1. **Synthetic Micro / Regression Corpus (15+ core scenes, PR & lane acceptance):**
   - Existing: `demo`, `title`, `grid`, `cards`, `moving`, `zoom`, `footage`, `alpha`, `odd`, `fractal`, `three`, `mattes`, `mblur`, `moving4k`, `cards4k`, `deep10`, expression rig (`research-astra-why-no-10x-2309.md` §3).
   - Permanent adversarial (`G6`, `research-correctness-gates.md`): `grain/noise`, `fade/dissolve`, `pan/zoom`, `rotation/scale`, `small-fast-object`, `occlusion-boundary`, `scene-cut-dense`, `static-flicker`, `small-screen-text` (VMAF-invalid — use PSNR/MS-SSIM/edge chart), `gradient/banding-sky`, `saturated-chroma-edges`, `near-black-detail`, `semi-transparent-over-footage`, `opposite-moving-layers-in-tile`, `pops`, `parts`.
   - Separate controls (never in geomean): engineered cursor-thrash (`H09`), loop controls (`H59`), invisible-layer storm (`B2`).
2. **Real-Project Production Corpus (3–5 projects, release/milestone gate — closes `#4301`'s blind spot):**
   - **R1:** Classic 3D + collapsed precomps + motion blur + DoF + WASM plug-in (Kinahan-class, `issue-4301.md` / `#4311`; confirm permission/anonymisation to commit or host privately).
   - **R2:** Multi-scene layered PSD project (reproduces `#4036` 773 GB disk-read class).
   - **R3:** Long-GOP 4K camera edit with cuts, dissolves, lower-thirds, and audio bed (`#3710`, `H07`/`H08` denominator).
   - **R4:** Heavy 2D FX / text / adjustment stack (`#2240`, `#3731` GPU-vs-CPU ping-pong).
   - **R5:** Real user edit histories (for `H07` 500-trace replay, anonymised metadata only, no raw media — `research-astra-slow-reuse-1228.md`).
3. **Interactive & Memory Stress Suite (addresses preview/OOM pains):**
   - Dragging a solid among 500 layers, scrubbing long-GOP 4K backwards, switching between 3 comp tabs (`#4185`), editing last effect on a 5-effect stack, editing an expression-driven camera (`#4179`), Puppet pin on nested precomp (`#2516`), 10-minute sustained export on laptop battery/plugged, export under 2/4/8 GB simulated cap (`#897`/`#4298`).

### 4.3 Platform & Hardware Matrix (Real Hardware Required — Headless VM Proves Zero GPU/HW)

| Platform Tier | Hardware Targets | Graphics / Encode / Decode Stack | Proof Role |
|---|---|---|---|
| **Headless Linux VM** (4 vCPU, no `/dev/dri`, ~7.8 GiB) | Current CI/dev box | CPU render, stock + patched SW craft-libs, SW helpers (pipe/shm), `G1` ffmpeg, `H05` fuzz, `H04` allocator, `S0`/`S6` counters | **Never** qualifies GPU, HW encode, thermal, or real-machine UX. Label all outputs `VM-only`. |
| **macOS Apple Silicon** | 1-engine base (M1/M2/M4/M5) + 2-engine Max (M2/M4 Max); optional Intel Mac (bitrate-only VT) | Metal/wgpu, VT HEVC/H.264/ProRes (+ alpha opt-in), `IOSurface` S4 spike (`H52`), heterogeneous fanout (HEVC∥ProRes, `H30`), QuickTime + Safari players | Primary Mac real-device gate (`H15`/`H16`/`H47`/`H74`/`H90`). Note: ProRes HW absent on plain M1 — probe, never assume. |
| **Windows NVIDIA** (AnayPC-class) | Ada/Blackwell dGPU (single + multi-NVENC if available) | DX12/Vulkan wgpu, NVENC H.264/HEVC (+ AV1 Blackwell/Ada, `UHQ`/`SFE` trials `H44`/`H100`), D3D11/CUDA S4 spike, Chrome + VLC | Primary Windows dGPU gate. |
| **Windows/Linux Intel** | UHD 770 (dual MFX) + Arc/Xe2 | QSV (`ICQ`/`QVBR`/`extbrc`/`lowpower` off `H45`), Linux VAAPI (DMA-BUF + HuC check) | Hybrid iGPU/dGPU contention (`H95`) & Linux HW gate. |
| **Windows/Linux AMD** | RDNA3/4 (RX 9070-class) | AMF (`quality`/PA/VBAQ `H46`/`H104` 10-bit trap check), Linux VAAPI | Vendor parity & 10-bit honesty gate. |
| **SW-Only / Low-RAM Fallback** | 4-core / 8 GB laptop, software GPU adapter | `S0` CPU, craft SW fallback, tight credit cap | Verifies small machines change **speed**, never correctness or crash. |

### 4.4 Consolidated Gate Ladder (Summary of `G1`–`G6` + Reuse + HW)

| Gate | Requirement | Numeric Pass / Kill |
|---|---|---|
| **G0 — Provenance & Noise** (`H01`) | Frozen SHA, four-binary (`main`/`head` × `stock`/`patched`), hash-asserted binary+patch+fixtures, ABBA×5 | Reject block: `>3%` steal, swap, `>5%` drift. Patched HEVC headline killed if `<1.5×` geomean vs stock. |
| **G1 — Independent Decode & Recon** | FFmpeg (+ nightly browser/VT/MF/dav1d) zero errors; encoder recon == independent decode pixel-exact (YUV+alpha); mid-GOP RAP seek match; exact frame count/dims/duration/sync | **0 mismatches** (hard fail). Inject deliberate 1-code perturbation to prove gate fires. |
| **G2 — BD-Rate & Quality** (`H14`) | 4 rate points, CQ **and** bitrate mode, PSNR-Y/U/V + MS-SSIM + VMAF mean & **p1** (camera ≥720p SDR only; text uses edge/PSNR), alpha over black/white/checker | Default CD: see Decision D3; HW Auto kill if BD loss `>15%` vs patched SW, `<0.3 dB` recovery, or post-buy-back `<1.5×` SW ⇒ Draft-only. |
| **G3 — Metadata & 10-bit Truth** (`H72`) | Bitstream VUI == container `colr`/`nclx`/Matroska; exact black/white/neutral codes; smooth gradient ramp `≫256` distinct 10-bit levels; HDR refused if unsupported; filename/UI depth == stream | **0 discrepancies**; silent downgrade = fail. |
| **G4 — Geometry/Format Matrix** | `2×2`, `63×63`, `65×65`, `127×71`, `1919×1079`, portrait, 4K, >4K; 8/10-bit; 4:2:0/4:2:2/4:4:4; alpha; `24000/1001`, `30000/1001`, `60`, 1–2 frame exports | Exact decoded dims & semantics, or clean upfront refusal with reason. |
| **G5 — File Safety & Atomic Publish** | Temp-same-dir + `fsync` + atomic rename across GUI/CLI/queue/helper; fault-inject cancel 10/50/99%, `kill -9`, disk-full, helper crash, same-path collision | Previous file byte-identical; no partial file at final path; cancel responsive during drain. |
| **G6 — Reuse Correctness** (`H05`/`H22`/`H23`/`H62`/`H63`/`H90`) | **512** directed edit histories (8×64, `research-astra-slow-reuse-1228.md`), cold oracle, metamorphic must-hit, 100% critical / ≥98% overall mutant-key kill; **256** hit/miss occupancy masks × `{1,8}` workers × `{HEVC,AV1}` = 1,024 configs; TOCTOU swap barriers; 2 h rational-clock rounding (`24000/1001`, `30000/1001`); player seek matrix (`1,920` seeks/release: QT/Safari/Chrome/VLC) | **0 wrong hits**, 0 torn bytes, 0 occupancy diffs, 0 stale authorizations, skew `<15 ms`, `≤1` tick / 2 h, seek p95 `≤ cold+100 ms`, false-miss `≤2%` eligible duration. |
| **G7 — HW Probe & Drift** (`H16`) | Out-of-process `≥30`-frame synthetic encode + independent decode + HW-ness verify (≤2 s cached, never blocks export start); pinned `(device, driver, OS, helper hash, codec, profile, WxH, depth)`; drift monitor | No row ⇒ no Auto HW for Balanced/Quality. `>20%` size or `>30%` time drift twice ⇒ quarantine & re-calibrate. Auto picks worse-than-SW `>10%` corpus ⇒ revert Auto default to SW. |
| **G8 — Economics & Eligibility** (`H07`) | 500 consecutive consented histories (whole-contract first, incl. seeds/refusals); closed-GOP tax, dirty+link share, idle fill accounting | Broad reuse killed to opt-in if perfect reuse saves `<10%` wait or helps `<15%` edits. `H06`: closed-GOP `≤3%` size / `≤2%` time, delivery `≤+5%` (kill `>10–15%`), dirty+link `≤10%` cold. Idle fill: `≥70%` useful CPU-s, `≤20%` wasted writes, preview regress `≤3%`, p95 interrupt `≤50 ms`. |

---

## 5. Rollout, Flag Strategy & CI-Disabled Governance

### 5.1 Unified Flag & Choice Surface (One Clean Contract, Not Scattered Env Vars)

We already have `crates/export/src/switch.rs` (`EFFECTCRAFT_TESSERA=1` for `Exact` features) and `crates/export/src/hardware.rs` (whole-or-refuse contract). Extend — do **not** duplicate:
1. **Exact/bit-preserving switches** (default-on only after `EXACT` + counter + timing pass; otherwise flag-off under `switch.rs` — never mixed with lossy switches).
2. **User-facing Export Encoder Choice** (persisted per preset, never silently overridden on update/driver change):
   - **`Auto`** *(presented default once probed)*: selects end-to-end pipeline `(render tier × encode backend × pixel format × session count)` only from verified calibration rows with hysteresis `≥1.5×`; falls back to SW pre-frame-1 with receipt on any failure.
   - **`Hardware`**: user forces media engine; still probe-gated for correctness (`NEVER` rules beat mode); discloses estimated `+X%` size trade; refuses unsupported alpha/10-bit/444/HDR instead of silently dropping; SW fallback only if user ticks *"Allow software fallback on failure"*.
   - **`Software`**: deterministic/archival; default for archival, low-bitrate, grain, and any uncalibrated GPU/driver.
   - **Orthogonal Intent**: `Draft/Fast` · `Balanced` · `Quality/Archival` · `Size-capped` · `Lossless/Alpha` (`research-hw-gpu-choice-2311.md` §1).
3. **Always-on Export Receipt** (structured JSON + 1-line summary log, built on `credits.rs`/`admission.rs` + `#3724` timing log): backend actually used, fallback/decline reasons, calibration row ID, reused/passthrough/dirty %, peak RSS/VRAM, S0/S8.0 work counters, audio mode, colour/range/depth tags, atomic-publish verdict.

### 5.2 Staged Promotion Ladder (Replaces Disabled CI)

With `CI` and `Export gate` manually disabled on `10wh/all` (`OVERHAUL.md` tail), **`QUALITY-GATE.md` replaces CI**:

1. **Stage 0 — Uncompiled / Staged (held):** e.g., `lead/r0056-b4` (`3a922f5d7`) — must compile cleanly & pass unit tests before touching `10wh/all`. **No merge while whole-workspace compile is unknown.**
2. **Stage 1 — Instrumentation / Docs / Tests (safe default-on):** `S0`/`S8.0` counters, `H01`–`H03`/`H07`/`H10` censuses, `G1`–`G5` harnesses. May merge `[skip ci]` with `<2%` overhead verified.
3. **Stage 2 — Opt-in / Flag-off Experimental:** `#177`/`#178`/`#183` (stay held until tests run), `H67` soundtrack swap (first reuse slice), `H06` cut-anchored linker, `H08` passthrough, `H15`/`H44`–`H48` HW knob experiments, `H65` idle fill, `H98` CoW linker, `S5` f16 storage, `H101` D3D12. **Hidden behind flag; counted declines, never silent.**
4. **Stage 3 — Shadow Validation & Canary (1% → 10% → 50%):** Run new cache/key/Auto-scorer decisions alongside legacy oracle in opt-in builds (`research-astra-reuse-2309.md` §6). Instant kill switch if confirmed stale hit or cold p95 `>+2%`.
5. **Stage 4 — Default-On Per Profile & Machine Class:** Only after `QUALITY-GATE.md` + applicable `G0`–`G8` pass **on real hardware** (for GPU/HW/player rows) on a **frozen SHA** with sequential ablation. Rollout matrix:
   - `EXACT` core fixes (`S6` caps + `MemoryHolder`s, `S9` cancel, `#4309` WASM zero-copy, `S1` byte keys): eligible repo-wide once tests pass.
   - `H67` audio-only reuse → `H06` partial CQ reuse: default-on for **matching CQ cohort only** after `H05`/`H22`/`H23`/`H62`/`H63`/`H90` + `H07` pass. Bitrate jobs remain whole-or-refuse unless `H88` clears its own contract.
   - `HW Auto`: enabled **per `(device, driver, OS, codec, profile)` row**, never globally; archival/low-bitrate/grain stay SW.
   - `patched craft-libs` / `x86-64-v3`: separate release-binary decision (see §6 & §9).

### 5.3 Eject / Revert Triggers (`QUALITY-GATE.md` §4 — No Debate, Instant)
- Any wrong frame/byte in `EXACT` or reuse fuzz, any torn file, any silent downgrade, any player/seam fail, or any OOM/crash.
- Kill criterion met post-merge, gain fails to reproduce, or path silently declines on defaults (GPU + disk-cache ON).
- Licence/patent conflict surfaced, or code turns out duplicative/dead.
- Action: flip flag off immediately (if safe) or revert as one PR/tip, record verdict in `HYPOTHESIS-TRACKER.md`.

### 5.4 Immediate Unblock Sequence (From Current `be9eac266aef` State)
1. **Unblock repo health first:** verify whole-workspace compile on `be9eac266aef` and reconcile local `10wh/all` (`6af25e988`) vs `fork/10wh/all` (`be9eac266aef`) vs uncompiled `lead/r0056-b4` (`3a922f5d7`) — **freeze merges** until compile + `H01` run.
2. **Cheapest high-value censuses (parallel, zero risky product code):** `S8.0` timer on Kinahan (`#4311`), `H01` four-binary gate + `H02`/`H03`/`H10` firing/residual census, `H07` whole-contract 500-trace screen, `H09` seek-ratio census.
3. **Safety & crash fixes (immediate user value):** finish `S6` (`Accountant` registration of 5 missing stores + unified `credits.rs` admission), `G5` atomic overwrite/cancel on GUI, `H72` Main10 check, `H05` admission suite (run `r0052–56` + `R0016` oracles).
4. **Targeted wins gated by census:** `H67` audio-only soundtrack swap (opt-in); `H13` one FFmpeg pipe + `H14` BD oracle (unlocks SW/HW encoder comparison cleanly); `H04` allocator decision; grid shared-producer (`research-astra-slow-cold-1228.md` §1) & title trailing-singleton (§3) only if census hits gates.
5. **Real-hardware gate window (Mac + AnayPC):** `H16` probe truth, `H15`/`H47` VT buy-back, `H44`/`H100` NVENC, `H45`/`H46`/`H104` Intel/AMD, `H90` player seek matrix.

---

## 6. Fork Experiments vs Upstreamable Maintainer Proposals (Arnav / Fred Claimed Topics)

Arnav/Fred have claimed **memory / plugin / encoding / exporting** upstream. Upstream enforces `unsafe_code = "forbid"` (`Cargo.toml:182`) and prefers clean, minimal, reversible, dependency-light PRs with zero unmeasured claims and no duplication of open PRs.

### Clean Split

| Track | Lives Where | Rules |
|---|---|---|
| **Upstreamable maintainer proposals** | Clean small PRs/RFCs to `storytold/effectcraft` (after Fred/Arnav sign-off) | Pure safe Rust (`unsafe_code = "forbid"` respected); no copyleft deps; no `mimalloc` unless maintainers opt in; no unverified speed claims; cites `#4301`/`#4311`/`#4226` & does **not** duplicate open PRs (`#4119`, `#4180`, `#4135`, `#3027`, `#3339`, `#4303`–`#4312`, `#5807`, `#5808`, `#5160`, `#5158`, `#5745`). |
| **Fork-only experiments** | `arnav-hiwarkar/effectcraft` `10wh/*` | Allowed: `patches/craft-libs-all.patch` experiments, quarantined `unsafe` (`mimalloc`, shm rings, zero-copy `IOSurface`/`CUDA`/`DMA-BUF`), GPL external tool pipes (`x264`/`x265`), aggressive QT encoder flags, local benchmark rigs (`bench/*`), speculative reuse (`#177`/`#178`/`#183`). |

### Proposal Shape by Claimed Topic

1. **Memory (RFC + 2–3 small safe PRs)**
   - *Coordinate with:* open `#4303`, `#4307`, `#4308`, `#4310`, `#4312`, `#3027`, `#5160`. Do **not** duplicate `#4303` or `#5160`.
   - *Proposal A:* **Unified `MemoryHolder` coverage** — register the 5 unbudgeted stores (`craft_source.rs` 384 MiB/source, `gif_anim.rs` 1 GiB/file, `roto.rs` 768 MiB, `sample.rs`, WASM idle instance pool) with eviction callbacks + explicit VRAM ledger for GPU pools (`#4079`). Pure safe Rust; fixes real `#4298`/`#897`/`#1215` crashes.
   - *Proposal B:* **Byte-based export admission & bounded queue** — upstream the clean `credits.rs`/`admission.rs` core replacing uncapped `into_par_iter` in `map_frames_while` (`pipeline.rs:306`), extending `#1763`/`#3458` rather than adding a second limiter (honour `#4301` `#4226` note + coordinate with `#5745`).
   - *Proposal C (RFC only until measured):* Buffer pool + `Arc` CoW (`#4308`) and opt-in `Rgba16Float` working format (matching `adv3d.rs:35`) — needs tolerance proof (`S5`). *Keep `mimalloc` / `snmalloc` as fork-only benchmark until Arnav/Fred decide on allocator policy.*

2. **Plugin (Alignment RFC + tiny ABI PR — zero competing JIT!)**
   - *Coordinate with:* open **`#4119`**, **`#5807`**, **`#5808`**, `#4306`, `#4309`, `#1996`.
   - *Proposal A:* **Zero-copy guest buffer write/read + kill `on_grid` redundant clone** (`wasm.rs:180-267`, `effects/src/plugin.rs:280`) and cap idle WASM instances (~2, per `#4310`). Pure safe Rust, independent of wasmi vs wasmtime!
   - *Proposal B:* **Time-dependence & purity contract in WASM ABI** (closes `#1996`, safely gates `#4306` call memoization) + **OpenFX-style ROI/tile query RFC** (enables multi-core tiling with `#4119` & `#4135`).
   - *Proposal C (RFC to plugin authors, e.g. SaberCraft in `#4301` §1):* Vector mask-path read API. *Do NOT propose a second runtime compiler while `#4119` and `#5808` are open.*

3. **Encoding (Architecture RFC — respects `unsafe_code = "forbid"` + licences)**
   - *Coordinate with:* `craft-video` maintainers, `#5695`/`#3833` colour/10-bit fixes.
   - *Proposal A:* **External Encoder Port trait + whole-or-refuse contract + `Auto/Hardware/Software × Intent` UX & receipt** (clean core from `crates/export/src/hardware.rs` — core crate stays pure safe Rust & WASM-safe, spawns no processes!). Host app attaches optional out-of-process helpers (FFmpeg LGPL pipe, VT, NVENC, QSV, AMF, VAAPI, SVT-AV1).
   - *Proposal B:* **`G1`–`G4` correctness/BD-rate/metadata truth gates** as upstream CI/nightly contract — specifically fixes `#3833` matrix mismatch & 10-bit ramp bugs (bug fixes, not perf!).
   - *Proposal C:* **Codec-patch upstreaming path** — extract verified, licence-clean improvements from `patches/craft-libs-all.patch` into focused PRs against `craft-libs` (only those passing `H01` + `G1`–`G2`!), **never** dump the monolithic 4-patch bundle. *Keep GPL x264/x265 pipes, SVT/Kvazaar binary bundling, and QT presets out of upstream core.*

4. **Exporting (RFC + 3 high-trust PRs)**
   - *Coordinate with:* `#3724` (timing log), `#3706` (CLI vs GUI), `#4303` (S0 counters), `#4311` (S8.0 Classic 3D timers).
   - *Proposal A:* **Atomic safe export publish (`G5`)** — temp-same-dir + `fsync` + atomic rename + responsive cancel-in-drain across GUI/CLI/queue. Zero risk, high user-value bug fix.
   - *Proposal B:* **Export Receipt + S0/S8.0 work counters** — extends `#3724` timing log with deterministic counters (allocated bytes, cache hits/misses + decline reasons, nested comps, Classic 3D MB/DoF/plugin split, CPU↔GPU bytes, backend chosen/rejected).
   - *Proposal C (long-term RFC, *after* `H05`/`H07`/`H67`):* **Revision-aware export / Export-as-Linking** — Phase 1: `H67` whole-stream video reuse with continuous AAC rebuild; Phase 2: cut-anchored closed-GOP CQ linker (`H06`) + passthrough (`H08`) only if `H07` proves broad user value and `H05`/`H22`/`H23`/`H62`/`H63`/`H90` are green.

5. **Cross-cutting upstream note on `#4301` closed PRs:** Offer clean, fresh, tested replacements only if Fred agrees — especially **hidden-layer occlusion skip** (replaces closed `#4305`, with GPU test coverage so `#4315`'s crash isn't repeated) and **S8.0 Classic 3D timing** (`#4311`). **Avoid** proposing `S1` key rewrite, `S2` precomp cache, or `S10` read-ahead without first testing against `#4303` and `#4074`!

---

## 7. Risk Register

| Risk Area | Specific Failure Mode | Impact | Mitigation / Gate |
|---|---|---|---|
| **Correctness** | Stale/wrong frames from cache (`7/15` repeat bug; `R0016` matte proxy; `r0056` equal-length replacement); **cache occupancy** changing CQ bitstream (`B1`: libaom differed `247/256` masks ext.!); **TOCTOU** source swap (`B3`); **invisible-layer** anchor shatter (`B2`); **AAC splice** (~2112 priming samples/joint); **silent alpha/10-bit/HDR/range downgrade**; **hidden-layer skip** wrongly culling blend/adjustment/matte-visible layers; **deadlock** in decode pool (`#4074`) | Shipped corrupt videos, destroyed trust | `H05` 512-history fuzz + mutant kill; `H23` 1,024-config occupancy sweep (else mandatory restart & re-price); `H63` barrier tests; `H67` single continuous AAC pass; `G1`/`G3`/`G4` whole-or-refuse + receipt; veto registry (`H19`); keep `#4074` per-source queue invariant. |
| **Correctness (HW)** | Silent SW fallback labelled HW (`allow_sw`); driver lies ("Main10" emits Main); BT/colour mismatch; non-deterministic VT output; `hvc1` tag omission breaks Apple players; thermal sag mid-export | Fake speed, broken playback, bad reviews | `H16` out-of-process `≥30`-frame probe-by-encoding + independent decode + HW-ness verify + drift quarantine (`H96`); explicit receipt. |
| **Memory & Stability** | Uncapped export frames (`16×1.4 GB` OOM crash `#897`); 5 unregistered stores growing unbounded (`#4298`); `mimalloc` RSS `+18.2%` grid / `+41%` cards4k (`720→1013 MiB` `[MEASURED]`); GPU VRAM leak over long queue (`#4079`) & test crashes (`#4314`/`#4315`); `speculate.rs` UHD horizon = `0` full 60-fr 2160p groups (`B4`); NVENC UHQ stealing GPU SMs from compositor | Crashes on 8–16 GB laptops; zero benefit on 4K idle fill | `S6` byte-bounded admission + all stores registered; `H04` strict RSS cap (`≤110%`) before shipping `mimalloc`; GPU VRAM tracking + periodic submit (`S7`); fix `B4` admission measurement before speculative scheduler; bound UHQ concurrency. |
| **Data Loss** | Cancelled GUI overwrite destroys previous output; partial/torn CAS cache entry read by concurrent export; `kill -9` / disk-full leaves corrupt file under final name | Unrecoverable user loss | `G5` temp-same-dir + `fsync` + atomic rename + fault injection; `H62` atomic CAS + verify-on-read + quarantine after 2 fails/24 h. |
| **Licence & Legal** | GPL `x264`/`x265` linked in-process or over shm (violation risk); `ffmpeg` GPL vs LGPL sidecar obligations; patent pools (HEVC/AV1/H.264/Kvazaar separate from BSD-3); OpenH264 Cisco binary conditions; nonfree codecs; AGPL/GPL contamination from reading competitors (`powermove` AGPL-3.0, `Lumit` GPL-3.0 — **ideas only, never copy code!**); code signing/notarization for sidecars | Shipping block, legal exposure | Craft MIT/Apache built-in fallback always; **pipes-only** for copyleft (`x264`/`x265`), **shm permissive-only**; never bundle nonfree; manifest+SHA-256 discovery (no silent downloads); clean-room implementations only; Arnav handles licence/patent/signing calls (`EXECUTION-PLAN.md` §6). |
| **Maintenance & Process** | **Merge > measure factory debt** (43+ merges with `Δx = 0`, 79% tracker unmeasured, `research-debate-anti-2354.md`); batch 4 uncompiled + unknown whole-workspace compile; 114+ hypotheses diluting focus; duplicate mechanisms vs upstream (`#4119`, `#4303`–`#4312`, `#5808`); `unsafe_code = "forbid"` drift between fork and upstream; quota walls stalling lanes (`OVERHAUL.md` tail: Claude/Astra quota walls + VM reboots) | Unmaintainable fork, wasted cycles, broken upstreamability | Enforce `QUALITY-GATE.md` + stop rule ("if merges >0 & Δx = 0 for 2 updates, freeze"); cap active focus to Top-10 keep-rows (`research-debate-anti-2354.md` §4); quarantine all `unsafe` cleanly; protect one frozen measurement SHA; never duplicate open upstream PRs. |

---

## 8. What to Deliberately NOT Do

Combined across `#4301` boundaries, `EXECUTION-PLAN.md` §8, `HYPOTHESIS-TRACKER.md` K01–K18, and live upstream overlap:

1. **Do NOT claim universal cold 10×** (or multiply isolated/different-contract numbers like `5.92× PNG × VT HEVC` or `50× matte+blur`). Always name regime, codec, allocator, quality contract, and denominator (`K06`, `K18`).
2. **Do NOT build a second WASM JIT/compiler** — `#4119`, `#5807`, `#5808` already exist upstream (`issue-4301.md` `#4226` table). Limit to ABI copy removal (`#4309`), instance cap (`#4310`), call memoization (`#4306` w/ `#1996`), and ROI/tiling contract.
3. **Do NOT reimplement open upstream fixes**: `#4180` (camera hoist), `#4135` (GPU ROI), `#3027` (CLI memory prefs), `#3339` (per-frame precomp memo), `#5160` (export cache cap), `#5158` (GPU first-CPU-FX skip), `#5745` (render thread limit), `#4196`/`#4785`/`#4824` (already merged).
4. **Do NOT merge more speculative product code** (HW knob packs `H44`–`H48`/`H94`/`H95`, fanout `H29`–`H31`/`H74`/`H75`, tile subdivisions `H35`–`H39`, exotic parked `H50`/`H52`/`H76`–`H83`/`H86`/`H88`, cross-project CAS `H61`) **until** workspace compiles and `H01`/`H02`/`H03`/`H07`/`H10`/S8.0 censuses report (`research-debate-anti-2354.md`).
5. **Do NOT use fixed-grid segments** (`K01`: ripple edit re-encodes `43–90%` vs `0.1–1.6%` cut-anchored sim).
6. **Do NOT send encoder hints/priors/ROI QP-delta maps** to external SW encoders (`K02`, cancelled task 28, libaom `0.97–1.15×`), **and do NOT carve an unapproved exemption for `H49` Vulkan QP maps**.
7. **Do NOT splice AAC** (`K14`: ~2112 priming samples/joint), **do NOT splice HW+SW or mismatched CQ/ABR/header segments**, **do NOT patch headers to force a splice**, and **do NOT allow fuzzy/approximate cache hits** (`K10`).
8. **Do NOT ship blind HW default-on, silent SW fallback labelled HW, silent alpha/10-bit/444/HDR/range downgrades, or `libaom-realtime`/OpenH264 as quality tiers** (`K05`, `K16`, `K17`).
9. **Do NOT copy code from `powermove` (AGPL-3.0) or `Lumit` (GPL-3.0)**, **do NOT use shm with GPL tools (`x264`/`x265`)**, **do NOT bundle nonfree codecs**, and **do NOT silently download helpers**.
10. **Do NOT run parallel VT sessions on same-engine Apple silicon by default** (`K15`: `+16%` M2 Max, `<1×` M5 Pro `[MODELLED]` external; heterogeneous HEVC∥ProRes only after probe).
11. **Do NOT build zero-copy `S4` (`H52`) before packed NV12/P010 (`H28`) is measured on real devices** (`K07`), **do NOT move read-ahead onto the decode pool ignoring `#4074`**, **do NOT trust headless VM numbers for GPU/HW/thermal claims**, and **do NOT report idle-cache time as cold speedup** (`K10`, always report wall-from-last-edit).
12. **Do NOT pursue**: warm daemon primary (`K08`: `0.10–0.15 s` startup), WGSL codec, AI upscale, scene-specific hacks, many-slice parallelism (`K09`), per-pixel damage masks / subpixel reprojection final export (`K11`), or `H99` APV native alpha / `H105` JPEG XS debug helper (both rejected at `10b1baef5`).
13. **Do NOT push to `storytold/effectcraft` or comment on `#4301`/`#4311`** until Arnav/Fred approve the upstream proposal set.

---

## 9. Decision List — Only Arnav / Fred Can Make

| # | Decision | Options | Recommendation (with evidence) | Owner |
|---|---|---|---|---|
| **D1** | **Upstream vs fork sequencing on `#4301` open/closed PRs** | (a) Wait for `matthewdonsemail-lab` on `#4303`–`#4312`; (b) Offer fresh clean PRs for abandoned/closed gaps (`#4305` hidden skip, `S6` 5 stores, `G5` atomic publish, `S8.0` timers) and coordinate directly on `#4301`/`#4311`; (c) Fork-only for everything | **(b)** — `#4305`/`#4313`/`#4314`/`#4315` were auto-closed Dec 25, while `#4303`–`#4312` sit stale since Nov 30. Ping upstream politely (Arnav/Fred) before coding overlapping PRs. | Arnav + Fred |
| **D2** | **Licence, patent, and binary-distribution policy for external encoders/helpers** | (a) Craft pure-Rust built-ins only; (b) Optional LGPL FFmpeg sidecar (user-installed or signed download with consent); (c) Bundle permissive helpers (SVT-AV1, Kvazaar, libaom, libvpx — patent review req.); (d) Separate GPL helper pack (`x264`/`x265` pipes-only); (e) Commercial x265 licence | **(b) + opt-in (c) behind helper port + craft fallback (a)**; keep (d) user-supplied/pipes-only until legal sign-off. Flag AOM/HEVC patent exposure explicitly before bundling any encoder. | Arnav + Fred (+ legal) |
| **D3** | **Reconcile BD-rate & byte-change acceptance bar for `CD` default & `HW Auto`** | (a) Strict `research-astra-hw-gpu-media-2309.md` §4 (`Fast +2%/p1 −1.0`, `Std +2%/p1 −0.5`, `Main10 +1%`); (b) Moderate `research-hw-gpu-choice-2311.md` §4 (`Draft ≤+25%`, `Balanced ≤+10%`, `Quality ≤+3%`); (c) `research-correctness-gates.md` §G2 (`≥1.25× ⇒ ≤+1.0%` avg / `≤+3%` worst) | **Use (c) for SW/codec changes, (a) for `Balanced`/`Quality` Auto HW, and `QT` Draft-only (≤+25% disclosed)** so users never get silently worse files (VT external gap `+41–101%` vs x265-slow shows why strict gates matter). | Arnav + Fred |
| **D4** | **Default `Auto` HW UX & uncalibrated GPU behaviour** | (a) Default `Software` everywhere until row exists; (b) Default `Auto`, which silently acts as `Software` on uncalibrated GPUs & discloses why; (c) Default `Auto` allowed for `Draft/Fast` without row | **(b)** — honours user choice (`Auto/Hardware/Software × Intent`), never blind, builds trust via explicit 1-line receipt. | Arnav + Fred |
| **D5** | **`unsafe_code = "forbid"` boundary & allocator (`mimalloc`) / `x86-64-v3` release builds** | (a) Keep `unsafe_code = "forbid"` everywhere, no `mimalloc`, single baseline CPU binary; (b) Allow quarantined `unsafe` in isolated host crate(s) / fork only; (c) Ship optional `mimalloc` (accept `+2–50%` RSS `[MEASURED]`: cards4k `3.82→6.85×`, grid `+18.2%` RSS, title `0%`) & dual `x86-64-v3` binary (`+13–31%` HEVC/VP9/AV1 `[MEASURED]`) | **Keep `forbid` in core engine + codecs; test `H04` arena vs `mimalloc` first** before accepting RSS jump; decide `x86-64-v3` launcher/packaging as a release engineering choice (agreeing with `#4301` 22:12 note). | Fred + Arnav |
| **D6** | **f16 working/cache storage (`S5`) & PNG byte-identical vs pixel-identical (`H97`)** | (a) Keep f32 everywhere + byte-identical PNG; (b) Allow f16 layer-cache storage (and `Rgba16Float` GPU matching `adv3d.rs:35`) after tolerance proof, keeping f32 for MB/depth accumulation; (c) Allow pixel-identical PNG (`H97`) | **Require tolerance + worst-error proof for (b)** (no literature bound exists, `issue-4301.md` R2 §8); **keep byte-identical PNG for `EXACT` race**, allow `H97` only behind opt-in or after contract change. | Arnav + Fred |
| **D7** | **Strategic bet: Cold-first vs Revision-first (`H06`/`H67`) vs Real-project 3D/WASM (`#4311`)** | (a) Chase PNG/cold-video 10×; (b) Bet revision-as-linking (`research-debate-alt-2354.md`); (c) **Three-pillar product priority**: (1) crash/memory/correctness + `S8.0`/WASM real-user lag, (2) `H67`→`H06` revision reuse (only proven >10× path), (3) `H01`+`H13`/`H14`+`H16` honest video cold/HW | **(c)** — directly fixes Discord user pains (3 h export, OOM, preview/plugin lag) while pursuing the only >10× export regime honestly and gating every investment on `H01`/`H02`/`H03`/`H07`/S8.0. | Arnav |
| **D8** | **Real-hardware test access & quota/compute budget** | (a) Stay VM-only; (b) Schedule dedicated quiet Mac (1-engine + Max) & AnayPC (NVIDIA) + Intel/AMD runs; decide on Claude/Astra quota reset vs alternate account for compiling batch 4 | **(b)** — headless VM cannot verify GPU, HW encode, S7, S4, thermal, or `#4314`/`#4315` crashes. Without real hardware, HW/GPU defaults stay OFF. | Arnav |
| **D9** | **Formal kill of `H49` (ROI/QP-delta & Vulkan quant maps)** | (a) Re-admit `H49` for HW; (b) Enforce `K02` kill completely (advisory analysis only, QP writes off — matching `r0052` eject) | **(b)** — same cancelled encoder-hint mechanism; reopen only on `≥1.3×` equal-VMAF oracle evidence (`HYPOTHESIS-TRACKER.md` K02). | Arnav |
| **D10** | **Production-project benchmark fixture (`kinahan` or public equivalent)** | (a) Synthetic corpus only; (b) Add anonymised/licensed Classic 3D + collapsed-precomp + WASM + PSD + long-GOP edit projects to release corpus; (c) Ask `#4301` author for reproducible slice/anonymised timings | **(b) + (c)** — without a real 3D/WASM/PSD project in our corpus, we will keep optimizing `title` while users wait 3 hours. | Arnav + Fred |
| **D11** | **Batch 4 (`lead/r0056-b4` @ `3a922f5d7`) & held drafts (`#177`/`#178`/`#183`)** | (a) Merge blindly; (b) Compile-verify & hold behind flags until `H01`/`H05`/`H23`/`H63` pass; (c) Drop/rebase onto clean base after `S8.0`/`H01` censuses | **(b)** for `#177`/`#178`/`#183` (keep held until tests pass); inspect & compile `3a922f5d7` before any push to `10wh/all`. | Arnav |

---

## 10. Summary Checklist of Everything Ready Next (Zero-Code Action Order)

1. **Arnav/Fred:** decide **D1–D11** (especially D1 upstream coordination, D2 helper/licence path, D3 BD budgets, D7 three-pillar priority, D8 real-device access, D10 real-project corpus).
2. **Once coding is authorised (first wave — proof & safety, no speculative features):**
   - Resolve `be9eac266aef` vs `6af25e988` vs `3a922f5d7` compile state; enforce merge-freeze until `H01` reports.
   - Run **zero-risk censuses**: `H01` four-binary gate, `H02`/`H03`/`H10` residual + firing census, `S8.0` Classic 3D/plug-in split (`#4311`), `H07` 500-trace whole-contract replay, `H09` seek-ratio census.
   - Land **safety/crash fixes**: remaining 5 `MemoryHolder`s + unified `S6` admission, `G5` atomic GUI overwrite/cancel, `H72` Main10 check, `H05` 512-history fuzz + `R0016`/`r0052–56` oracles.
3. **Second wave (gated strictly on wave-1 numbers):**
   - `H67` audio-only soundtrack replacement (opt-in) → `H06`/`H08` only if `H07` + `H05`/`H22`/`H23`/`H62`/`H63`/`H90` pass.
   - `H13` one FFmpeg pipe + `H14` BD oracle (cleanly prices SW vs patched vs HW).
   - Upstream clean RFCs/PRs in Fred/Arnav's claimed topics (**memory / plugin / encoding / exporting**) per §6.
   - Real-device Mac/AnayPC/Intel/AMD calibration & `H90` player seek proof before flipping **any** HW/GPU default on.
