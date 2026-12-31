# EVERYTHING — EffectCraft render / export / encode engine

**Fork only:** `arnav-hiwarkar/effectcraft`, branch `10wh/all`,
head `a9b99e32e1c77ee5c692dd0bc50ee2f294971bc5` (verified 2026-12-31 ~10:00 IST).
**Storytold untouched.** Fork CI off; merges are quality-gate GO only,
independent review, exact-head, sequential.
**Baseline for every gain claim:** v0.27.1, unless a row says otherwise.
**Deadline context:** code scope 2026-12-31 11:28 IST; proof on physical
Mac / AnayPC is explicitly *not* in that window.

> **The one-sentence verdict.** There is no universal cold 10× — measured,
> modelled, or hidden. What exists is one incremental content-addressed DAG
> whose sink is export-as-linking: render/encode only what is dirty, reuse
> sealed segments for the rest, choose hardware/software encoding by probed
> silicon and calibrated quality, and prove every claim with counters and
> receipts. Regime wins are real and sometimes >10×; the general cold win
> measured so far is 1.50–1.55× on the demo whole export, best cold
> 5.92× byte-identical PNG in its regime, modelled 2.0–3.1× demo /
> 6.2–7.9× title. Anyone quoting a bigger number without its regime
> denominator is lying with true numbers.

Evidence labels used everywhere below, never blurred:

- **MEASURED** — paired or directly instrumented on a named rig/build.
- **MEASURED-EXTERNAL** — measured by others (Neon research corpus,
  upstream PR authors); not yet reproduced in-product.
- **MODELLED** — arithmetic/bandwidth/queue model; a hypothesis with a
  kill criterion, not a result.
- **HELD** — measured but blocked by a correctness failure; must not ship
  or be claimed.
- **UNMEASURED / UNPROVEN** — design or code exists; no qualifying number.
- **CLAIMED** — an author's number we have not verified.

Merged ≠ enabled ≠ measured. Most of the ~220+ PRs merged into `10wh/all`
are flag-off, opt-in, diagnostics, shadow audits, or receipts. No flag in
this document is promoted by this document.

---

## 1. Architecture in one page

```
edit ──► immutable snapshot (Rational64 time, generation/epoch)
           │
           ▼
     consumer-driven bounded DAG ── node key = BLAKE3-256 over canonical
           │                         encoding of ALL inputs: project
           │                         subtree, media identity+generation,
           │                         effect/plugin ABI+version, colour
           │                         recipe, encoder config+version, VBV,
           │                         segment phase, quality tier
           ├── demand: preview (visible ROI, epoch-cancelled)
           ├── demand: export sink (packed NV12/P010, admission-bounded)
           └── demand: idle precompute (speculative, capped, salvageable)
           │
     placement per node: CPU / GPU-resident / HW-decode / HW-encode /
     SW-encode / WASM (compiled) / reuse-from-CAS — chosen by measured
     crossing cost, never by habit; every crossing counted
           │
     one memory governor: every store registered, weak holders,
     cost-per-byte eviction, admission before allocation
           │
     export = linking: sealed closed-GOP segments (CAS) spliced at
     packet level + one monolithic AAC encode (never splice AAC)
           + atomic .part → ffprobe verify → rename → receipt JSON
```

Decisions that define the system (full list in §4):

1. **One DAG, many sinks.** Preview, export, idle precompute and repeat
   export are the same graph queried at different fidelity/deadline.
   #4301's in-render DAG framing (S2/S3) and the fork's delivery CAS are
   two halves of this; neither alone is the product.
2. **Identity before reuse.** A cache hit is a proof obligation: key covers
   every input that can change a pixel or a packet. Wrong frame = fail,
   not a tuning issue. Reuse stays shadow-only until identity proof passes
   (§3.17, §5).
3. **Encoding is a user choice with a receipt.** Auto / Hardware /
   Software × intent tier. Forced modes are never silently overridden.
   Auto only after probing silicon and calibrating quality; fallback only
   before submission, always with a stated reason in the receipt.
4. **Hidden work is the biggest cold win.** Work nobody can see —
   occluded layers, off-rect pixels, repeated text rasterisation,
   camera re-evaluation, precomp rendered twice — is eliminated by
   witness/census, not by faster kernels.
5. **Bandwidth, not FLOPs, bounds GPU.** 4K RGBA16F is 66 MB/pass,
   7.96 GB/s per pass at 60 fps (MODELLED). Fuse passes, keep residency,
   convert to NV12/P010 exactly once, zero CPU roundtrip.
6. **Proof is a subsystem, not a report.** Counters, receipts, paired
   harness and kill criteria (§5) gate every promotion. A speedup the
   checker cannot falsify does not exist.

---

## 2. Coverage matrix — every area

Status key: **Fork** = `10wh/all` today · **#4301** = storytold issue
#4301 + its 11-PR stack (0/11 merged, all CONFLICTING, zero checks,
untouched since 2026-11-30; reference only, never transplant) ·
**Upstream** = other open storytold PRs (733 open / 600 merged census,
2026-12-31). Fork is 83 commits behind storytold `main`; "upstream
better" rows are take-or-reimplement candidates, not yet in the fork.

| # | Area | Fork today | #4301 / upstream | Better | Evidence |
|---|---|---|---|---|---|
| 1 | Text / vector | Near-absent: 1 real PR of 222; delayed styled-text samples (#246, flag-off); census draft #374 HOLD unbuilt | #4301 symbolic-retention design; upstream rect-culling family 4.7× text MEASURED (author) | **Theirs** | UNMEASURED both sides in fork |
| 2 | WASM plugins | Counter only (#244 diagnostic); in-place guest-memory draft #372 HOLD unbuilt | #4309 in-place / #4306 memo / #4310 cap unmerged; upstream compiled execution #5808 + staging #5842 + A/B harness #5807 | **Upstream** | FilmMatch >85% of frame MEASURED diagnostic; JIT gain MODELLED |
| 3 | Classic 3D | Fragments: shadow indexing #223, overlap recheck #248, casters/backdrop; census draft #375 HOLD unbuilt | #4301 S8.0–S8.6 design; upstream GPU residency #4235 1.4× CLAIMED | **Theirs** | UNMEASURED; S8.0 census never run |
| 4 | Advanced 3D | GPU parity measured-FAIL (software adapter) | #4314 shadow-once concept (closed unmerged) | Theirs (concept) | Eligibility uncounted |
| 5 | Preview | Dirty spans #221 (default), prefetch #224/#236, hidden-pane prune #241, foreground reserve #234, cancel-skip #253/#303 flag-off; epoch-cancel draft #371 HOLD unbuilt | #4301 problem evidence + S9 epoch; upstream cache precision #5764/#5150 | Fork mechanism / theirs evidence | p95 1.25–2.5× MODELLED; cancel-after-return gap |
| 6 | Memory | Admission + packed sink; demo 3876→1121 MB MEASURED; governor draft #373 HOLD unbuilt | #4301 S5/S6 store-coverage list; upstream OS cache-pressure #5737 | Split | PARTIAL: 5+ stores unregistered |
| 7 | GPU ROI / damage | Occlusion/damage/sparse breadth, residency slices (27, opt-in) | Upstream GPU ROI #4135 | Upstream on ROI | MODELLED; no Mac proof |
| 8 | Camera-once | — | Upstream expression-camera once-per-frame #4180 | **Upstream** | UNMEASURED in fork |
| 9 | Rect culling | Partial (sparse/damage) | Upstream styled-layer/Curves rect culling #4879/#4878, #1505/#3017 family, 4.7× text MEASURED (author) | **Upstream** | Take-first candidate |
| 10 | HW encode | Choice/calibration/receipts #215/#239/#243/#286/#304/#308; VT 10.7–17.2× MEASURED **not equal quality** | #4301 silence; upstream #4240 hook-only sanctioned seam, #1840 stale | Fork design, neither proof | UNPROVEN silicon at matched quality |
| 11 | SW encode / SVT-AV1 | Opt-in SVT quality path #168/#170; AV1 3.2× patched-bench MEASURED; **default build still stock codecs** | #4301 silence | Fork | MODELLED defaults; licence/helper pending |
| 12 | GPU rendering (full) | Residency slices opt-in; parity measured-FAIL on software GPU; HDR-output residency draft #370 HOLD | S7 design, #4315 closed unmerged (crashes on author's machine) | Fork narrowly; neither is "full GPU" | MODELLED, no physical-adapter proof |
| 13 | CPU+GPU placement | Crossing accounting, Auto trials, fallback receipts | No placement economics in #4301 | Fork | MODELLED (transfer slice 1.004–1.16×) |
| 14 | Pipeline / scheduling | Non-deadlocking batch, credits, admission; counters MEASURED | S2 in-flight wait (deadlock risk) | Fork | GOP-lane variant MEASURED slower — off (§3.14) |
| 15 | Pre-render / pre-encode | Speculative sealed groups, idle guards #242/#260, shadow audit #287; seal draft #365 open | Idle-refine framing (preview only) | Fork design | Click-wait 10.20× MODELLED, session 1.10×; survival UNMEASURED |
| 16 | Re-render / reuse | Delivery CAS, packet splice, proof; H07 zero usable histories | In-render DAG framing S2/S3 | Split | 36.9× MEASURED but **HELD**: 7/15 wrong frames |
| 17 | Decode | H09 receipts, seek work, HW-decode admission draft #368; HWdec 1.069× MEASURED | S10 warning; #4313 failing/closed | Fork narrowly | Below 1.30× kill bar; seek MODELLED |
| 18 | Audio / mux | One-AAC-pass #175, soundtrack slice #237 flag-off, never splice AAC | Silence | Fork, weakest fork area | UNMEASURED in-product |
| 19 | Colour | Packed sink, LUT fusion #249, Main10 truth checks | f16-as-recipe precision design | Fork | Bytes MEASURED; quality MODELLED |
| 20 | Draw / composite | Occlusion/damage/sparse; opacity-witness draft #369 HOLD unbuilt | Rendered-precomp opacity witness concept; Kinahan hidden work >85% frame MEASURED diagnostic | Split; witness is top gap | Regime 5.6–12.5× MODELLED slice |
| 21 | Export / data movement | Admission, fused NV12/P010 132.7→12.4 MB/4K MEASURED bytes, linker | Uncapped `par_iter` diagnosis | Fork mechanism | Reuse HELD (row 16) |
| 22 | Proof / identity | Checker #267 (fails forged/missing/collapsed), G1–G6 gates, H05/H22/H62, receipts; paired-harness draft #367 | Real project, retraction honesty | Fork architecture | Identity partial — the gating item |

Take-first upstream list (reimplement or merge after independent review,
in this order): **#5842 #5807 #5823 #5158 #5321 #4878 #5764 #5847 #4977
#5407**, plus #5808 (WASM compiled), #4135 (GPU ROI), #4235 (Classic3D
GPU), #4180 (camera-once), #3339 (precomp-twice), #5737 (cache pressure).
Zero perf PRs merged upstream since 2026-12-26 except our own 10WH wave,
which upstream `main` already contains.

Open fork drafts at head `a9b99e32` (27 open): #364–#375 final-push lanes
(HWenc audit, precompute seal, worker failure, proof pairing, HWdec SEI,
opacity witness, GPU HDR residency, epoch cancel, WASM copy, governor,
text census, Classic3D census) — all draft, `[skip ci]`, HOLD until
built + independently reviewed at exact head; design drafts #269–#281;
held #177/#178/#183 untouched (identity/calibration proof required);
#338/#361 HOLD. Nothing in this list is claimed as shipped speed.

---

## 3. Area designs

### 3.1 Text / vector
Retain text/shape/mask as **symbolic** nodes in the DAG (glyph runs,
path geometry, style) and rasterise only at the sink's resolution/ROI.
Cache key = (text, font identity+version, shaping, style, transform
class, raster scale). Repeated identical rasterisation is counted first
(census draft #374, `EFFECTCRAFT_…` opt-in) — promotion requires the
census to show ≥10% recoverable whole wait in a named regime; until then
this is UNMEASURED and the fork's weakest coverage area alongside audio.
Rect culling (§3.9) is the near-term win; symbolic retention is the
structural one. Preserve glyph coverage, HDR and transparent pixels
exactly; a cheaper raster that changes coverage is a wrong frame.

### 3.2 WASM plugins
Three stacked wins, in order: (a) **copies** — move frames directly in
guest memory, no host staging buffers (#372 draft, upstream #5842;
bounds-checked whole-range before any byte is written, absent neighbours
zeroed so a pooled instance cannot leak the previous call, readback
re-borrows after the call for memory growth, trap/error never touches
the frame); (b) **memoisation** — skip unchanged plug-in calls by
input-hash key for expensive calls only (#4306 concept, ≥50 ms, bounded
store under the governor); (c) **compiled execution** — wasmtime-style
compile-on-demand with pixel checks vs the interpreter (upstream #5808,
opt-in, default build unchanged), measured with the per-plug-in A/B
timing + first-differing-pixel harness (#5807). This is the Kinahan
FilmMatch lane (>85% of frame, MEASURED diagnostic) — highest-value
upstream take. Fuel, trap rollback, depth and strict errors are part of
identity; JIT gain is MODELLED until #5807-style A/B numbers exist.

### 3.3 Classic 3D (and advanced 3D)
Run the S8.0 census before optimising: count per-frame Classic3D stage
cost (shadow, backdrop, casters, overlap, shading) on real projects
(draft #375, timing only). Existing fork fragments — shadow indexing
beyond 64 casters (#223, ≥75% fewer visits target, transmission order
intact), overlap recheck + dispatch counting (#248), sparse backdrop
demand (#227) — stay flag-off until the census shows where the wait is.
Upstream GPU residency #4235 (1.4× CLAIMED) is the candidate path;
advanced-3D shadow-once (#4314 concept) needs eligibility counting
first. GPU parity is currently measured-FAIL on a software adapter;
no Classic3D GPU claim without physical-adapter parity (§5).

### 3.4 Preview
Preview is a DAG query with a deadline: input → first correct visible
pixel → exact settle. Mechanisms: deduplicated damage spans (#221,
default; aligned nested dirty-span debug p95 1062.616→1.975 ms MEASURED
isolated), prefetch charged only for new jobs (#224/#236), hidden-pane
prune (#241), foreground reserve during export (#234), cancelled-render
skip (#253/#303 flag-off), and epoch cancellation (draft #371: a
superseded software render stops midway, frame is **not** cached,
re-render whole — cache-poison sweep at every check point). Upstream
invalidation precision #5764/#5150 is the take candidate. Gate:
≥1,000 scheduled inputs/group, p95 ≤0.80× control, export wall ≤1.02×,
zero stale frames / lost replacements / audio underruns. Modelled p95
gain 1.25–2.5×; the cancel-after-return gap is the known hole.

### 3.5 Memory — one governor
Every store registers with one governor: render cache, disk cache,
decoded animations, packet queues, PNG scratch, helper retention, GPU
allocations. Holders are weak; eviction is cost-per-byte value
(GreedyDual-Size style, #4307 concept), never plain LRU; eviction may
only take entries with strong-count 1 and idle >2 s, so worst case is a
re-decode — same pixels, slower (draft #373). Admission precedes
allocation: bounded export memory (#4303 S6 concept), packed sink
(§3.13), PNG arena headroom (#302), idle-scratch retention guard (#263).
Measured anchor: demo peak 3876→1121 MB. OS cache-pressure response
(upstream #5737/#4407) closes the loop with the platform. Gate: pressured
RSS ≥10% lower at ≤2% wall cost per mechanism; half-memory claims need
peak ≤0.50× on the stated scope with simultaneous host+helper+device+
spill accounting — shared allocations counted once, peaks reported
separately. 5+ stores are still unregistered: PARTIAL, stated plainly.

### 3.6 GPU ROI, damage, residency
Propagate ROI/damage **backwards** through the DAG so nodes render only
demanded rects; tiling off by default (zoom/dirty/8K only). Keep the
canvas GPU-resident through HDR output (draft #370); schedule CPU steps
outside GPU segments; async pooled readbacks; no-readback display;
periodic submit. wgpu/Metal hazard: 2.3 MiB/pass MEASURED-EXTERNAL —
coalesce ≤12 passes, flush every 24–32. Fusion: 5 passes
39.8→7.96 GB/s MODELLED; split at ≤12 textures / 8 ops. Render passes
for blend, compute for blur/scopes/YUV; no MSAA for 2D (analytic AA);
`vello_cpu` below ~2k paths. Pools: transient aliasing, decoded ring
8/track, static LRU. "Full GPU" is a defined claim: 100% of picture
operations accounted on device, zero CPU picture work, zero unknowns —
not currently met anywhere.

### 3.7 Camera-once
Expression/camera evaluation once per frame, memoised by (frame,
camera identity, expression inputs), instead of per layer that reads it
(upstream #4180). Small, mergeable, identity-trivial; take early.
UNMEASURED in fork — measure with the census counters before claiming.

### 3.8 Rect culling
Styled layers and Curves carry a provable affected rect; pixels outside
are never drawn, shaded, or read back (upstream #4879/#4878 family,
4.7× on text MEASURED by author). Same family: precomp-used-twice
renders once (#3339), hidden-under-opaque skip via rendered-precomp
opacity witness (draft #369: topmost eligible precomp drawn early via
the normal body; if every canvas pixel has alpha exactly 1.0 and finite
RGB, layers below are skipped — eligibility is strict: plain 2D,
Normal blend, opacity exactly 1, no matte/masks/styles/effects/
collapse/proxy/blur, no expression or plug-in inside, veto if any layer
below evaluates an expression). Hidden-work elimination is where
5.6–12.5× MODELLED slice wins live (Kinahan P08); each cull needs a
witness, not a heuristic, and a counterexample test.

### 3.9 HW encode (VideoToolbox / NVENC / QSV / AMF / VAAPI)
Probe **silicon**, not the encoder list; a listed encoder that fails the
5-frame smoke is quarantined. Session semaphore (HW 1–2 sessions);
concurrent-session admission only at ≥1.20× median. Calibration is
per-device, per-codec, per-profile, per-rate, per-intent, from decoded
pictures at matched quality (VMAF-NEG mean+harmonic+p1+p5, 10-clip
corpus); stale/conflicting/clamped rows are rejected, never averaged
(#282/#304/#308/#310/#328/#341/#352/#364). Known traps encoded as
rules: NVENC temporal AQ off (VMAF −0.17…−4.73 MEASURED-EXTERNAL),
`split_encode` off, multipass explicit; QSV silently ignores
extbrc/lookahead — verify in logs; AMF vbaq conflicts with cqp — use
vbr_peak+preanalysis; VT `-allow_sw 0 -realtime 0`, spatial_aq, hvc1
Main10 P010, rate/timing readback verified (#193/#188). BD-rate vs
x264-medium MEASURED-EXTERNAL: NVENC HEVC −30%, AV1 −40%; QSV AV1 −38%;
AMF AV1 −33%; x265-slow −44%. HW is 4–8× faster within ~1.2 VMAF at
high bitrate; SW saves 20–40% at tight bitrate — that asymmetry *is*
the Auto router's intent gate. Fork VT 10.7–17.2× is MEASURED at
**unequal** quality and must never be quoted as an equal-quality win.

### 3.10 SW encode / SVT-AV1
Ship upstream SVT-AV1 v4.3.1 (not a PSY fork), 10-bit 4:2:0 Main,
SDR+HDR, out-of-process worker with static `libSvtAv1Enc`, `lp`/RAM caps
(4K OOM 15–25 GB reported — caps are a correctness feature), tiles
1080p col 1 / 4K col 2, saturates 16–20 threads. Licence BSD-3-Clear +
AOM patent grant; Sisvel residual is counsel's, flagged not stalled.
x265 avoided (GPL + royalties). Tier ladder MODELLED (§4.2); external
anchor MEASURED-EXTERNAL (M3 Ultra, VMAF95): p9 +0.4% bitrate vs
x265-slow at 11.7× faster, p6 −23.3% at 4.9×, p4 −28.1% at 3.3×,
p2 −38.6% at same speed; NVENC AV1 +7% at 12.5×; VT HEVC +127.5%.
Fork patched-bench MEASURED: HEVC 3.5–6.2×, AV1 3.2×, H.264 2.9×,
ProRes 4.5× — with the default build still on stock codecs until the
helper/licence boundary is owned (§4.4). Encoders are 42–68% of demo
CPU (MEASURED, different builds): this lane matters, and its numbers
are bench numbers until the paired harness (§5) runs them whole-job.

### 3.11 GPU rendering + CPU/GPU placement
Placement is economics: each node carries measured CPU cost, GPU cost,
and crossing cost (upload/readback bytes + sync). Auto placement trials
with fallback receipts; CPU wins small/static/passthrough/thumbs, GPU
wins ≥360×360 resident chains (MODELLED threshold, calibrate per
device). Zero-copy where proven: VT IOSurface/CVPixelBuffer in/out,
NV12/P010 ingest, RGBA16F linear working space, one conversion total;
AV1 readback goes to SVT. Fences, not device sync; frame pool 8–16.
Count transfer bytes once; ROI and full-frame damage are separate runs.
Parity gate before any placement promotion: CPU-vs-GPU frame parity on
a physical adapter (`EFFECTCRAFT_REQUIRE_GPU=1`), zero unknowns.

### 3.12 Pipeline / scheduling / worker
Consumer-driven bounded DAG with credits and admission; export runs in
a worker process (parent owns run/item/module IDs, output commit, total
grants, helper consent; charge GOP/decode/GPU/helper retention until
release or reap; suppress idle work under foreground load). Foreground
progress during export is a requirement, not a nicety: funded reserve
(#234), wakeup on completion/credit return even during pause, queue
items whose worker died fail loudly (draft #366) instead of hanging.
Stage times must account for ≥98% of wall without double-counting
overlapping clocks. Helper-process parallelism upstream
(#3664/#3740/#3790) is the reference; RFC-0031 reopens only if measured
transport overhead >5%.

### 3.13 Colour / packed sink
Working space RGBA16F linear; colour recipe is part of node identity
(f16-as-recipe discipline from #4301). LUT fusion with integer-depth
rounding (#249); packed NV12/P010 sink fused into the last pass —
132.7→12.4 MB per 4K frame MEASURED bytes; SDR `Rgba8Unorm` narrowing
where the recipe proves it; Main10 truth: ten-bit claims verified
against supported formats, never substring-matched (the #356 lesson).
Quality of every narrowing/fusion is MODELLED until BD-rate/VMAF rows
exist; bytes are MEASURED, quality is not.

### 3.14 Pre-render / pre-encode (idle work)
Speculative export during idle: debounce 3 s/8 s, priority by
age+cost-proximity, half the cores max, 15% CPU / 20 MB/s caps,
epoch-cancel with salvage, pin undo, pause/purge UX. Sealed closed-GOP
groups only (draft #365: whole UHD/HD groups); revalidate every
submitted input including lookahead; never rewind to the last emitted
keyframe; withhold the uncertain tail. Idle guards already merged
flag-off: limit lookahead after >30% unused frames (#242) / >20%
unused packet bytes (#260). Modelled click-wait gain 10.20×, session
gain 1.10× — both MODELLED; survival rate over real edit histories is
UNMEASURED (H07: zero usable histories today; 500-trace collection not
done). Gate: ≥70% useful speculative CPU, ≤20% wasted writes, ≤3%
preview penalty, interruption p95 ≤50 ms. **GOP-lane parallelism is
off**: `EFFECTCRAFT_GOP_RAM` MEASURED slower with duplicate decode
(small-CPU and 720p, larger output); promotion needs ≥1.30× median
whole-job on the target regime, measured — modelled budget fixes do
not reopen it.

### 3.15 Re-render / reuse — export as linking
Segment the timeline into closed-GOP groups (2 s default MODELLED knee;
shot-anchored hybrid phase 2; 1 s GOP costs −1.5 VMAF MEASURED-EXTERNAL
and +6.3% overhead MODELLED). Dirty resolution expands by dependency
radius and snaps to segments; global passes invalidate bit-exact.
Splice plan per segment: Reuse (CAS hit) or Encode. Stitchable encoder
settings are mandatory and trap-laden: x264 `--stitchable`, x265
`--no-open-gop --stitchable --repeat-headers`, SVT `--irefresh-type 2
--scd 0`, fixed keyint = segment, no cross-segment refs, byte-identical
extradata. CAS: BLAKE3-256 over canonical key (all inputs, ABI, encoder
version+config, VBV), SQLite WAL index, tmp→hash→fsync→rename, LFU
with pinning. Twelve splice gates + differential fuzz before any
segment is trusted. Equivalence tiers 0–3; monolithic Tier 0/1 claims
are impossible — claim Tier 2/3 only. Headline discipline: 158× at 1%
dirty on 600 s is MODELLED arithmetic, **not** a result; 36.9× repeat
is MEASURED but HELD (7/15 wrong frames); soundtrack-only linking
17.53× MEASURED-EXTERNAL at 60 s, 1.67× including seed. Identity proof
gate (§5) decides when shadow becomes supply.

### 3.16 Decode
Seek/decode pool with H09 receipts: join source generation, stream,
request, sample and attempt to one delivery outcome; count actual pipe
bytes including discarded work. HW decode admitted per-stream after
probe (leading-SEI / identity edit-list admission draft #368);
zero-copy only when GPU returns allocation identity + release fence.
Repeat-seek protection from HW lookahead flag-off (#280). Measured
HW-decode gain 1.069× — below the 1.30× kill bar, so HW decode is a
correctness/placement tool today, not a speed claim. Long-GOP UHD
alternating-cut seeks vs sequential controls; repeated/absent PTS,
reordered pictures, orientation, GOP seams, surprise cuts all in the
harness. Source-copy (passthrough) eligibility needs exact timing,
configuration and seek proof.

### 3.17 Audio / mux
Audio is a DAG too — currently the weakest area. Rules that already
hold: encode AAC **once, monolithically** (#175); splice PCM, never
splice AAC; soundtrack-only revision reuses video segments and
re-encodes audio whole (#237 flag-off). Still missing: measured exposed
cost of repeated Opus/FLAC pulls and conform races, priming/padding
exactness, effects preroll, WAV/AIFF PCM paths, mux order, marker skew
<15 ms. No new audio shortcut until a measured cost and an exact PCM
reference exist. Silent-AVC repeat audits reject audio outright
(draft #361) rather than ignoring it.

### 3.18 Proof / identity (summary; §5 is normative)
Checker #267: offline verdict fails forged, missing, or collapsed
picture comparisons — a zero exit code alone never certifies a speedup.
Identity shadow diagnostics (#307) never supply frames. Every mechanism
above ships with counters (§5.2), a receipt (§5.3), a numeric kill
criterion (§5.4), and a flag (§4.3) — or it does not ship.

---

## 4. Decisions and user customization

### 4.1 Decisions taken (fork, binding until superseded with evidence)

| Decision | Rule |
|---|---|
| Encoder choice | Auto / Hardware / Software is a user-visible choice, independent of GPU-render choice (#215). Forced Hardware proves physical use or refuses (#239/#243); forced Software bypasses hardware entirely. Only Auto may fall back, only before submission, always with reason + receipt. No silent fallback, no silent downgrade, ever. |
| Auto router | Probe silicon + 5-frame smoke (cached) → hard gate (profile/alpha/4:4:4/archival capability) → intent gate (tight bitrate → SW; speed intent → HW) → calibrated quality row must exist for this device+codec+rate+intent → session semaphore → atomic `.part` → ffprobe verify → receipt. Failures quarantine the device row. |
| Reuse | Shadow-only until identity proof (§5.4). Wrong frame = fail. Held #177/#178/#183 stay held. |
| GOP parallelism | Off. MEASURED slower; ≥1.30× median whole-job to reopen. |
| Audio | PCM splice + one monolithic AAC. Never splice AAC. |
| Segments | Closed-GOP, 2 s default, stitchable settings, fixed keyint. |
| Memory | One governor, registered stores, cost-per-byte eviction, admission before allocation. |
| GPU | Residency + fusion + one packed conversion; CPU wins small/static. Parity on physical adapter gates promotion. |
| Flags | Risky work flag-off/opt-in; promotion only via §5 gates. Merged ≠ enabled. |
| Licences/helpers | Arnav obtains; flag, don't stall. Integrate now, official later. SVT-AV1 v4.3.1 out-of-process; no x265; no PSY fork. |
| Byte output | May change if better and proven; intentional byte changes are declared in the receipt. |
| Upstream | Storytold untouched from this fork. #4301 stack is reference, never transplant. Take-first list §2. |

### 4.2 User customization — tiers

Two orthogonal axes, both user-facing, both recorded in the receipt:

**Axis 1 — encoder route:** `Auto` (default; probed + calibrated, may
fall back pre-submission with reason) · `Hardware` (forced; refuse if
unproven) · `Software` (forced; deterministic, archival-safe).

**Axis 2 — intent tier** (maps to per-codec settings; values MODELLED
until the calibration corpus lands):

| Tier | SVT-AV1 (MODELLED) | HW intent | Use |
|---|---|---|---|
| Draft | p10/9, CRF 38/40 | fastest HW, quality floor stated | previews, review copies |
| Fast | p8, CRF 32/34 | HW preferred | social/delivery speed |
| Balanced | p6, CRF 28/30, variance-boost, tf1, sharpness 1 | Auto decides by bitrate gate | default delivery |
| Quality | p4, CRF 24/26, ac-bias, QM | SW unless HW row proves parity | masters |
| Archival | p2, CRF 18/20 | SW forced unless user overrides | archive; HDR CRF −2 |

All tiers: `tune=0`, closed keyint ≈5 s (32N+1) for monolithic,
keyint = segment for linked export. HW calibration seeds MODELLED:
VT HEVC q archival 74/76, balanced 62/66; NVENC cq archival H.264
16/17, HEVC 18/19, AV1 22/24; QSV global_quality archival HEVC 15/16,
AV1 22/24 — seeds only; the installed table comes from decoded-picture
calibration on the user's own device, and Auto refuses rows it cannot
verify. Deliberately lower-quality modes are labelled as such in UI and
receipt; the Auto quality promise (what "Balanced" guarantees in VMAF
terms) is an Arnav/Fred decision (§4.4), not an engineering default.

Further user controls (proposed surface, each maps to a flag in §4.3):
preview quality/resolution + epoch-cancel; memory budget (governor cap,
spill policy); idle precompute on/off + CPU/disk caps + purge; reuse
on/off + CAS size cap; GPU route Auto/CPU/GPU (independent of encoder
route); HW decode on/off; export worker concurrency. Defaults must be
the safe position: reuse shadow, precompute capped, Auto calibrated or
Software.

### 4.3 Flag inventory (representative; regenerate before relying)

Experimental behaviour is opt-in via `EFFECTCRAFT_*` env flags, off by
default unless a §5 gate promoted it. Regenerate the authoritative list
from the tree at the head you are testing:

```sh
git grep -rhoE 'EFFECTCRAFT_[A-Z0-9_]+' -- crates/ | sort -u
```

Load-bearing examples at `a9b99e32`: `EFFECTCRAFT_GOP_RAM` (off, killed
this regime), `EFFECTCRAFT_HW_DECODE` / `EFFECTCRAFT_HW_PREFETCH` /
`EFFECTCRAFT_HW_KEEP_REVISITS`, `EFFECTCRAFT_REQUIRE_GPU` (proof runs),
`EFFECTCRAFT_PLAYBACK_QUEUE_RESERVE`, `EFFECTCRAFT_PNG_ARENA_HEADROOM`,
`EFFECTCRAFT_TESSERA*` (graph/damage/holds family), `EFFECTCRAFT_GPU_*`
(residency/placement/planar family), `EFFECTCRAFT_SPLICE_REPLAY` /
`EFFECTCRAFT_AVC_LINK_SHADOW` (shadow reuse), `EFFECTCRAFT_PARALLEL_AAC`
(experimental; monolithic rule still governs promotion). Draft-only
flags in open PRs: `EFFECTCRAFT_PRECOMP_COVER` (#369),
`EFFECTCRAFT_WASM_IN_PLACE` (#372), `EFFECTCRAFT_EXPORT_MEMORY_GOVERNOR`
(#373). Flag audit at the Dec-30 checkpoint: 26 flag-off slices,
**enable none** without its gate. Every receipt records the full flag
set actually in force; a run with unrecorded flags is not evidence.

### 4.4 Open decisions (owner → safe position until resolved)

| Owner | Decision | Safe position |
|---|---|---|
| Arnav | Primary 5× denominator, project mix, targets; consent for blind projects + 500 edit histories | Report release-relative and incremental separately; no general claim |
| Arnav + Fred | Physical devices/operators: Mac (Arnav), AnayPC NVIDIA (Fred), Intel/AMD coverage; driver-exclusion owners | Missing device = unqualified row; software adapter clears nothing |
| Arnav + Fred | Helper ownership/packaging/signing/support; #4240 hook, #805, craft-libs policy | Stock codecs are the release control; no helper distribution |
| Arnav + Fred | Auto quality promise, calibration authority, adapter preference, 4:4:4/alpha/archival behaviour, lower-quality labelling | Exact verified rows only; no range expansion |
| Arnav (+Fred policy) | SDK/helper/redistribution/patent review (NVENC runtime, SVT-AV1, Sisvel); RFC-0031 if transport >5% | Exclude unresolved binaries; current process boundary |
| Arnav | Fork identity, targets, signing authority, rollback owner | Internal qualification only; distribution on hold |

---

## 5. Verification — harness, counters, receipts, device packs

### 5.1 Paired harness (normative)
Baseline v0.27.1 pinned by SHA (`2a24a6de4` ledger pin; record the
resolved tag commit), candidate pinned by SHA, same immutable project +
media, one active comp, full duration, no missing assets. ≥5 balanced
ABBA/BAAB blocks per scene×contrast, ≥20 launches; fresh process +
empty application stores + recorded OS/driver cache state = cold;
warm/repeat reported separately, seed-inclusive session always shown.
Reject whole blocks for swap, >3% steal, >5% control drift; preserve
candidate failures. Time launch → published output → exit, including
probes, failed attempts, audio, flush, cleanup. Report matched block
totals, scene medians, geometric mean, ratio of summed waits, worst
scene, project-clustered 95% intervals — plus route counts, declines,
quality, size, simultaneous peaks next to wall time. Verify every
frame (framehash), PCM, timestamps, seeks, metadata, and destination
replacement; deterministic bytes or predeclared native samples.
Tracing that changes dispatch or costs >2% invalidates the run.
Scenes: 29 regression + 34 discovery + ≥15 blind projects per claimed
codec/regime; discovery windows at 60/300 frames, 1080p/4K, raw/AVC/
HEVC/ProRes, with one-hole, reveal, strict-missing-input and dense
controls. The checker (#267) must fail forged/missing/collapsed
comparisons before any number is read.

### 5.2 Counters (minimum set, always on in proof runs)
Per node/frame/job, joinable by (job, frame, sample, parent, attempt,
submission): demanded vs rendered rects; hidden-work witness hits/
declines; cache hits/misses/refusals by store; identity-shadow false
hits / dirty recall; GPU dispatches, crossings, upload/readback bytes
(counted once), residency breaks with reason; decode attempts, pipe
bytes incl. discarded, seek distance; encoder route requested vs
actual, sessions, queue stalls, drain time; segment reuse/encode/
refusal with gate that decided; speculative CPU useful/wasted, bytes
written, survival; governor admissions/refusals, evictions, peak RSS
(host/helper/device/spill separately); preview epoch cancels, stale
frames (must be 0); audio priming/padding/skew. Unknowns are counted
as unknowns — a route with unaccounted work cannot claim residency,
reuse, or speed.

### 5.3 Receipt (one JSON per export, machine-readable)
Requested vs actual: route (Auto/HW/SW), device + driver + helper
version/hash, codec/profile/level, tier + concrete settings, bitrate/
quality target and measured bits, calibration row ID or refusal reason,
fallback chain with reasons, segment plan (reused/encoded/refused +
keys), audio plan, flag set, input project/media hashes, output
ffprobe summary + framehash digest, counters summary, wall breakdown
accounting ≥98%, intentional byte-change declarations. Stale,
conflicting, clamped, truncated, mixed-provider or wrong-provider
receipts are rejected by the verifier (#282/#304/#308/#364 lineage) —
the receipt is evidence, and forged evidence fails the run.

### 5.4 Kill criteria (numeric, predeclared)
- Any wrong frame/sample/destination damage → mechanism off, claim void.
- Identity: zero false authorizations, 100% dirty recall, ≤2% missed
  eligible duration over ≥64 histories × 8 families + mutant attack
  (undo, one-tick, source replacement, eviction, torn write, restart)
  before reuse supplies frames.
- HW encode: ≥1.5× encoder and ≥1.30× whole vs patched SW at matched
  quality (BD-rate worst-case +2%, Main10 +1%) per device row, else the
  row does not exist and Auto does not choose it.
- HW decode / GOP lanes: ≥1.30× median whole-job or stay off
  (HWdec 1.069× and GOP_RAM slower are the current measured verdicts).
- Preview: p95 ≤0.80×, export ≤1.02×, zero stale/underruns.
- Precompute: ≥70% useful CPU, ≤20% wasted writes, ≤3% preview
  penalty, interrupt p95 ≤50 ms; stop if ideal prediction saves <10%
  of summed wait or helps <15% of edited exports.
- Memory mechanisms: ≥10% pressured-RSS cut at ≤2% wall cost.
- Cold 5× claim: lower 95% bound ≥5× on the declared denominator/mix.
  Not met. Not claimed.

### 5.5 Mac pack (Arnav's Mac; owner Arnav/Eve)
Physical Mac, AC, fixed power mode, quiet, trusted binaries, clean
account. Clone fork `10wh/all`, pin exact SHA, record host (model,
chip, RAM, displays, `sw_vers`, power), toolchain, ffmpeg/ffprobe.
Build CLI release locked; optional stock v0.27.1 build from tag in a
separate worktree — never substitute branch tip. Runner: same project,
ABBA pairs, `/usr/bin/time -l`, `vm_stat` before/after, ffprobe
streams+packets, framehash, digests, counters JSON. Sections (run only
the requested one): cold baseline (verify both arms really CPU/SW,
identical dims/FPS/range/colour/rate); GOP budget (≥300-frame UHD,
byte-compare packets/frames/digest, seam ±1 frame, cancel/overwrite);
VideoToolbox forced HW encode + native decode helpers (hashes saved,
`-allow_sw 0` proven, receipt requested-vs-actual); Auto calibration
corpus; GPU residency with real adapter (`EFFECTCRAFT_REQUIRE_GPU=1`,
parity vs CPU); preview epoch-cancel under export load; repeat/reuse
shadow audit. No SSH, no pushes, no installs into the app, no default
changes. Return: host.txt, SHAs, commands, receipts, counters,
framehashes, failures — redacted evidence bundle, not a verdict word.

### 5.6 AnayPC pack (Windows/NVIDIA; owner Fred/Onee-san)
Same harness, Windows arm: NVENC HEVC/AV1 + NVDEC forced/Auto with
session limits and quarantine behaviour; QSV/AMF rows if silicon
present (verify QSV log traps, AMF vbr_peak path); GPU residency/ROI
on the physical NVIDIA adapter with CPU parity; Classic3D GPU (#4235
candidate) census + parity; WASM compiled A/B (#5808/#5807) on the
FilmMatch-class project; installer-scope smoke (per-user vs per-machine)
only if packaging is in scope. Driver version pinned and recorded;
a PC bridge probe alone must fail strict Hardware. Same evidence
bundle shape as Mac so rows are comparable across devices.

---

## 6. Predicted gains vs v0.27.1, per regime

Read the label column first. **No universal 10× exists in any row.**
Rows do not multiply: mechanisms overlap, and isolated ratios composed
arithmetically are how false 50× claims happen.

| Regime (denominator) | Gain | Label | Basis / caveat |
|---|---|---|---|
| Cold demo whole export | 1.50–1.55× | MEASURED | Fork rigs; paired v0.27.1 harness (§5.1) still owed |
| Cold demo, full system enabled | 2.0–3.1× | MODELLED | Synthesis model; flags currently off |
| Cold title/grid | 6.2–7.9× | MODELLED | Title 5.92× byte-identical PNG MEASURED in-regime |
| Historical summed screen (8 scenes×3 fmt) | 2.81× (852.56→303.54 s) | MEASURED, historical | Moving refs, patched arm, fixed order; not current speed |
| Hidden-work slice (Kinahan P08) | 5.6–12.5× slice | MODELLED | Hidden >85% frame MEASURED diagnostic; whole-job less |
| Rect-culled text (upstream) | 4.7× | MEASURED-EXTERNAL | Author numbers, #4879 family; not in fork |
| Classic3D GPU (upstream) | 1.4× | CLAIMED | #4235; census + parity owed |
| Preview p95 | 1.25–2.5× | MODELLED | Mechanisms merged flag-off; §3.4 gate owed |
| Memory peak (demo) | 3876→1121 MB (3.46× less) | MEASURED | Governor incomplete; pressured regimes vary |
| Packed sink data | 132.7→12.4 MB/4K frame | MEASURED bytes | Quality MODELLED |
| SW encode bench (patched) | HEVC 3.5–6.2×, AV1 3.2×, H.264 2.9×, ProRes 4.5× | MEASURED bench | Default build stock; whole-job = demo row |
| SVT-AV1 vs x265-slow @VMAF95 | p9 11.7× (+0.4% bits), p6 4.9× (−23.3%), p4 3.3× (−28.1%), p2 1× (−38.6%) | MEASURED-EXTERNAL | M3 Ultra corpus; calibrate ours |
| HW encode equal quality | 4–8× encoder, ~1.2 VMAF at high bitrate | MEASURED-EXTERNAL | BD-rate §3.9; fork silicon UNPROVEN |
| VT encode fork rig | 10.7–17.2× | MEASURED, unequal quality | Never quote as equal-quality |
| HW decode | 1.069× | MEASURED | Below 1.30× kill bar — off as speed claim |
| GOP-lane parallelism | <1× (slower, duplicate decode) | MEASURED | Off; §3.14 |
| GPU fusion bandwidth | 39.8→7.96 GB/s (5 passes→1) | MODELLED | 2.3 MiB/pass hazard MEASURED-EXTERNAL |
| Idle pre-encode | 10.20× click-wait, 1.10× session | MODELLED | Survival UNMEASURED (H07) |
| Repeat export (near-total reuse) | 36.9× | MEASURED but **HELD** | 7/15 wrong frames; identity gate §5.4 |
| Repeat/revision, honest range | 10–30× regime, ≥2× revision geomean target | MODELLED | Seed-inclusive session always reported |
| Soundtrack-only revision | 17.53× @60 s, 1.67× incl. seed | MEASURED-EXTERNAL | In-product UNMEASURED |
| 1%-dirty 600 s linking | 158× | MODELLED arithmetic | Explicitly not a claim |
| General cold 10× / 5× | — | **Does not exist / not met** | Lower-95%-bound gate §5.4 |

What would change these numbers: Mac/AnayPC paired receipts (§5.5/5.6)
move HW/GPU rows from MODELLED to MEASURED or kill them; identity
proof un-holds reuse; the text/Classic3D censuses size rows 1/3;
500 edit histories size precompute. Until then this table is the claim
ceiling, and release/performance claims stay on HOLD.

---

## 7. Sources

Fork state: `10wh/all` @ `a9b99e32`, ledger tail to 2026-12-31 ~10:00
IST (27 open PRs; #362/#363 merged that morning; #364–#375 draft HOLD).
Audit: `AUDIT-4301-VS-OURS.md` + `audit4301/{section-stack,
section-encode-export,section-gpu-draw,section-reuse-memory,
section-storytold-prs,review-369-371,review-372-375}.md` (2026-12-31).
Requirements/plan: `REQUIREMENTS.md`, `FINAL-PLAN.md`, `LEDGER.md`,
`MAC-VALIDATION.md`, `MAC-HANDOVER.md` (factory-next). Research:
`research-final/{cloud-research-0927,gemini-neon-hwenc,
gemini-neon-svtav1,gemini-neon-gpu,gemini-neon-reuse}.md` — external
numbers are labelled MEASURED-EXTERNAL/MODELLED above and are not
fork results. In-repo companions: `docs/render-engine-plan/README.md`,
`MASTER-PLAN-4301.md`, `FACTORY-NEXT.md`, `gpu-placement.md`.

---

## Research+design swarm update 2026-12-31 ~10:36 IST

Head verified live before this update: `5c8932061c` (moves; re-verify).
Open PRs then included #387 SVT tiers, #388 text-vector, #386 preview/memory/ROI,
#385 export windows, #383 coverage/fusion, #380 packed GPU handoff, #378 rect-culling,
#377 wasm+classic3d, plus HOLD drafts #369-375, #364/#365/#368, #361, #338.
Held #177/#178/#183 untouched. Storytold untouched, CI off.

### Cloud researchers launched (Codex Cloud, orchestration local)
6 `codex exec --cloud` design lanes, no edits, thread IDs in
`factory-next/research-design-cloud/*.jsonl` on the orchestration VM:
arch, gpu-cpu, encode, preview, memory-proof, draw-text-wasm.
Their output feeds the coding orchestrator via SHARED-BOARD.md; treat any
number they return as MODELLED until paired measurement.

### Neon research synthesis (all labelled, none is a product claim)
- GPU: bandwidth-bound; 4K RGBA16F 66MB/pass, 7.96GB/s@60 MODELLED;
  wgpu Metal hazard 2.3MiB/pass MEASURED-EXTERNAL, coalesce <=12 passes,
  flush 24-32; fusion 5 passes 39.8->7.96GB/s MODELLED; zero-copy
  VT/IOSurface; CPU wins passthrough/thumbs/static, GPU >=~360x360 resident.
- HW encode: probe silicon not encoder list; no silent fallback; receipt
  requested vs actual. BD-rate MEASURED-EXTERNAL vs x264med: NVENC HEVC
  -30% AV1 -40%, QSV AV1 -38%, AMF AV1 -33%; HW 4-8x faster within
  ~1.2 VMAF high bitrate, SW saves 20-40% tight bitrate. Temporal AQ
  MEASURED VMAF -0.17..-4.73: disable.
- SVT-AV1: tiers Draft p10/9 CRF38/40, Fast p8 32/34, Balanced p6 28/30,
  Quality p4 24/26, Archival p2 18/20 MODELLED, tune0, closed keyint ~5s.
  External M3Ultra VMAF95 MEASURED-EXTERNAL p6 -23.3% at 4.9x vs x265slow.
  RAM/lp caps mandatory (4K OOM 15-25GB reported). Licence BSD-3-Clear+AOM,
  Sisvel residual = counsel decision, do not stall coding.
- Reuse/pre-render: 2s closed-GOP segment MODELLED knee, shot-anchored
  phase2; BLAKE3-256 CAS canonical key all inputs; stitchable flags
  x264/x265/SVT irefresh2 scd0; PCM splice + monolithic AAC, never splice
  AAC; 12 splice gates + differential fuzz. 158x 1%-dirty MODELLED only.
- Pipeline: stage DAG bounded credit queues, never drop offline (block),
  audio paced to video frontier; MODELLED 3-layer 4K60 HDR PCIe
  10.03GB/s copy vs 0.053 zero-copy; fused convert; front-moov;
  governor L0-L4 degradation.
- Preview: EditGen+SeekEpoch freshness, audio clock master, Mailbox
  latency1, scrub 28.7ms@60Hz MODELLED; proxy AssetId switch <=1 frame,
  export locked to originals; scopes fused compute <=0.5ms MODELLED;
  demand DAG Merkle dirty interval, JIT crossover 0.75 frame budget.
- Micro: unfused RGBA32F 426B/px 47ms DRAM floor 4K vs 18B/px 1.99ms
  L2 tiling+fusion MODELLED; pyramid blur sigma>4, pooled slabs+bump
  arena 0 steady allocs, RGBA16F storage/f32 math, SIMD FTZ/DAZ,
  dirty/occlusion culling, tetrahedral LUT.
- Broad (27 additions): zero-copy+Vulkan Video, tiled DAG ROI fusion,
  sandboxed decoder workers, CAS node cache, ACES2/OCIO HDR, audio
  clock/flicks, deterministic golden CI+fuzz, thermal scheduler,
  event-sourced persistence/resumable export, transcript/paper-edit,
  OpenFX/Wasmtime, RAW, local AI, proxies, CRDT, cloud burst, QC,
  observability, motion graphics, OTIO, EXR/AOV, C2PA, HDR10+, MCP,
  WebGPU parity, spatial. Phase after spine/proof, not before.

### Gaps fed to coding orchestrator (ranked, acceptance = paired proof)
1. Opacity witness / hidden-work elimination (#369) — Kinahan >85% frame
   MEASURED diagnostic; regime 5.6-12.5x MODELLED.
2. Text/vector symbolic retention + census (#374/#383/#388); upstream
   rect-culling 4.7x text MEASURED-EXTERNAL take-first.
3. WASM compiled + in-place (#372/#377); upstream #5842/#5807/#5808.
4. Classic3D census then residency (#375/#377); upstream #4235.
5. Preview epoch-cancel (#371) + cache precision upstream #5764/#5150.
6. Governor store registry (#373) — 5+ stores unregistered.
7. HW/SW encode calibration+receipts at matched quality (#338 HOLD
   false-completion must clear first); SVT tiers #387.
8. GPU residency parity on physical adapter; packed handoff #380.
9. Reuse identity proof before any promotion; 36.9x HELD 7/15 wrong.
10. Audio/mux weakest area: PCM splice + monolithic AAC proof.

### Predicted gains vs v0.27.1 (never quote without regime)
Demo whole export 1.50-1.55x MEASURED; best cold PNG 5.92x MEASURED
byte-identical; title PNG 6.2-7.9x MODELLED; demo H264 2.0-3.1x MODELLED;
graded/FX 1.8-2.5x MODELLED (aggressive 2.5-4.5x); preview p95
1.25-2.5x MODELLED; repeat partial 2-10x / near-total 10-30x MODELLED,
36.9x HELD; memory demo 3876->1121MB MEASURED. No universal cold 10x.
Promotion gate: Mac/AnayPC paired receipts, frame parity, matched-quality
encode, counters valid. Until then flag-off/opt-in only.

## Manager/orchestration coverage — 2026-12-31 ~10:45 IST (deadline 11:28 IST)

Head at writing: `56aeed7576` on `10wh/all` (verify live, moving). Open vs
`10wh/all`: 35 PRs incl. held #177/#178/#183 (untouched), docs #269–#276/#281,
code drafts #361/#365/#369/#373/#377/#378/#383/#385–#399. Fork only, CI off,
storytold untouched, GOP_RAM off, no flag promotion without paired proof.
Claude/Opus limit hit (resets 14:10 IST): Astra 6.3 / Sol 6.2 + Codex Cloud
only. Local VM = orchestration/board/mergers only; coders/reviewers/researchers
= Codex Cloud (`codex exec --cloud`, verified live) to keep local load light.

### Nothing-missed checklist (smart / process / direct)

| Aspect | Smart system | Direct improvement in flight | Process / proof |
|---|---|---|---|
| Identity/damage | BLAKE3 CAS node keys, early cutoff, damage-span dedupe (default-on, measured p95 1062→1.975ms isolated) | opacity witness #369, identity audits #361/#395 | wrong frame = fail, hash/header identity mandatory |
| Unchanged frames | interval dirty + temporal radius, retained symbolic, ROI pruning | rect-culling #378, camera-once #386, glyph fusion #383/#388 | paired frame parity vs v0.27.1 |
| GPU rendering | residency, pass coalescing ≤12, fusion 39.8→7.96GB/s MODELLED, ROI | packed handoff #380/#390, pointwise fusion guard #398, Classic3D order #393 | parity measured-FAIL headless; Mac/AnayPC receipts gate |
| CPU/GPU placement | transfer-evidence placement, tiling+fusion 426→18B/px MODELLED | particle/matte/blur borrowing lanes | counters: bytes moved, passes, stalls |
| HW encode | probe silicon, Auto/HW/SW user choice, calibration, receipt, no silent fallback, temporal AQ off | calibration sufficiency #396, #338 HOLD false-completion | BD-rate external NVENC AV1 −40%/QSV −38%/AMF −33% vs x264med; forced-mode proof pending |
| SW encode | SVT-AV1 tiers p10/9→p2, CRF, RAM caps, pin version in cache key | tier-by-throughput #387 | external p6 −23.3% @4.9× vs x265slow; licence BSD-3-Clear, counsel residual |
| Decode | HWdec lease pool, exact seek backward+forward, keyframe index | lookahead guard #280 | 1.069× measured <1.3 kill for broad pool |
| Pre-render/pre-encode | idle speculative closed-GOP segments, live encoder session, budget+dirty planning #392 | idle sealing #365, budget planner #392 | click-wait 10.20× MODELLED, session 1.10× — never quote click only |
| Re-render/reuse | export-as-linking, 2s closed-GOP MODELLED knee, stitchable flags, never splice AAC | repeat audits #361/#395 | 36.9× HELD (7/15 wrong), 158× 1%-dirty MODELLED only |
| Pipeline | stage DAG, credit queues, block offline never drop, audio paced to video frontier, worker isolation | export windows #385, worker failure #366 merged | modelled PCIe 10.03→0.053GB/s zero-copy 4K60 HDR |
| Preview | EditGen+SeekEpoch freshness, audio clock master, proxy AssetId switch ≤1 frame, adaptive Q tiers #397 | epoch-cancel, scope bounds | modelled scrub 28.7ms@60Hz, scopes ≤0.5ms |
| Memory | one governor, registry of 5+ stores, reserve-before-dispatch, L0–L4 degrade | governor counts #373, eviction jitter #391 | measured 3876→1121MB demo |
| Text/vector/WASM/Classic3D | census, rect-cull, glyph runs, wasmi cache #399, guarded compiled policy #377/#389 | #378/#383/#388/#393/#399 | theirs-better areas; upstream take-first #5842/#5807/#5823/#5158/#5321/#4878/#5764 studied read-only |
| Colour/data | ACES2/OCIO, RGBA16F linear storage f32 math, tetrahedral LUT, fused convert NV12/P010 | packed sink #382 merged, fusion #398 | fused bytes 132.7→12.4MB/4K measured |
| Audio/mux | PCM cache+splice, monolithic AAC, front-moov, rational timescales | #384 merged | weakest area, explicit gap |
| Proof/QC | paired harness #367 merged, receipts, kill criteria, golden frames, fuzz | receipt validation #395 | promotion gate: 5 pairs, pinned SHAs, parity, valid counters |
| Broad/next | sandboxed decoders, event-sourced persistence, transcripts, QC, observability, CRDT/cloud-burst phased after spine | research lanes only | Neon broad 27 additions, phased, not claims |

### Predicted gains vs v0.27.1 (label every quote)
MEASURED: demo cold 1.50–1.55×, PNG 5.92× byte-identical, memory
3876→1121MB, damage dedupe isolated, fused-convert bytes.
MODELLED: title PNG 6.2–7.9×, demo H.264 2.0–3.1×, graded/FX 1.8–2.5×
(aggressive 2.5–4.5×), preview p95 1.25–2.5×, repeat partial 2–10× /
near-total 10–30×, HW encode 4–8× faster at ~+1.2 VMAF high-bitrate.
HELD/KILLED: repeat 36.9× wrong frames, GOP reuse slower (promote only
≥1.30× median whole-job), HWdec broad pool 1.069×.
**No universal cold 5×/10× measured.** 5× path = HW encode+HW decode+GPU
residency together (~18× MODELLED, Opus challenge) + identity/reuse regimes;
each needs Mac/AnayPC paired receipts before default-on.

### Coordination rules (binding to deadline)
1. Claim lane on SHARED-BOARD before coding; read board + open PRs, no duplicates.
2. Independent review GO/HOLD exact-head; merger sequential, MERGE-LOCK first wins.
3. Flag-off/opt-in until proof; wrong frames, silent fallback, licence risk = HOLD.
4. User customization: Auto/Hardware/Software × Draft/Fast/Balanced/Quality/Archival.
5. Verification: Mac pack (VT HW enc/dec, GPU parity, 5 paired receipts) +
   AnayPC pack (NVENC/QSV/AMF, real GPU); re-pin pack to final head before use.
6. Final 11:28: verify head/open, report once, refresh whiteboard, disable watchdog.
