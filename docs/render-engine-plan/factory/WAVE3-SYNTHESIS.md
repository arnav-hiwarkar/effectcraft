# EffectCraft · Wave 3 synthesis

## Verdict

**Start with duplicate damage intervals and a possible playback stall during export.** For cold rendering, test where dependency walks abandon reuse, one more caster disables indexing or a changing effect forces a static input to render again. These tests decide how much of a shared render graph is worth building.

**No new timings and no general cold 10×.** O–V inspected `10wh/all@6af25e988689`. The [prior synthesis](FACTORY-SYNTHESIS.md) remains the historical baseline. Seven of 15 cross-build picture edits differed. Cause remains open. Keep new reuse decisions private and compare them with fresh output.

## New small changes, ranked by value of the first test

| Rank | Change | Deciding check |
|---|---|---|
| 1 | Deduplicate equal changed spans **at each child return**. Merge inclusive frame ranges privately for preview. [V §1](v-tiny-opts.md) · [P §5](p-dag-deep.md) | Four aligned placements at eight levels turn one trim into 65,536 pairs. Require ≥5 ms less invalidation p95 and full coverage on staggered, reversed and one-tick edits. |
| 2 | Skip timeline disk probes when the native cache has zero **frame** entries. Batch probes when populated. [V §3](v-tiny-opts.md) · [S §4](s-preview-precompute-deep.md) | Fit 100k frames with only layers cached, then add one unrelated frame. Drop below 1 ms saved per paint or on stale indicators. |
| 3 | Keep the first 64 Classic casters indexed and scan the tail in order. [O §1](o-hidden-deep.md) | Sweep 63/64/65 surviving casters and light slots 16/17. Require ≥75% fewer sparse visits and identical transmission against a full scan. |
| 4 | Charge prefetch capacity only for newly admitted jobs. Separately try the next proven live preview donor when a weak reference expired. [S §§2–3](s-preview-precompute-deep.md) | Two running holes in four slots should leave two starts. Drop donor retry at zero rescued draws after existing holds. Never pin a series. |
| 5 | Read the original Set Channels pixel before writing. Borrow Color Stabilizer references and uncropped motion endpoints. [P §§3–4](p-dag-deep.md) · [T §9](t-temporal-decode-deep.md) | Each avoided UHD float clone removes 126.6 MiB of payload. Measure actual peak, extended lifetimes and misses separately. |
| 6 | Test exact-zero screen mattes before Classic shading on bounded inputs. Stream the focus-radius maximum. [O §§2,4](o-hidden-deep.md) | Require ≥70% fewer fragment calls on the aperture. Preserve inverted exteriors, faint pixels and padded-grid arithmetic. |
| 7 | Retry pointwise tables on subspans after 32 misses. Omit unused luminance when scene detection is off. [R §§2–3](r-compiler-deep.md) | Check every lookup and all three RGB histograms. Drop if dense float repair costs more than it saves. |
| 8 | Skip optional particle push and lifespan arrays when unused. Merge long sorted read logs linearly. [V §§9,14](v-tiny-opts.md) | Test post-move lifespan, identity conflicts and truncation. Require ≥10% CPU grid saving or ≥20% lower lock p95 respectively. |

## Larger changes, ranked by investment priority

1. **Guarantee foreground progress.** Reserve room for one missing playback frame during export. Account for retained encoder memory and keep idle work suspended. Then test retaining the exact canvas below a dragged title against ordinary layer hits. [S §§1,6–7](s-preview-precompute-deep.md)
2. **Share proven input work within a job.** Start with a static child certificate and a native prefix shared by centre and neighbour reads. Preserve ordered ports, geometry and every guest call. Extend to a bounded graph of distinct requests only if local rules lose. [P §§2–4](p-dag-deep.md) · [R §§1,8](r-compiler-deep.md)
3. **Bound temporal storage by actual inputs.** Intern selected Timewarp endpoints, solve identical coarse flow origins once and protect due AVC pictures from seek preroll. Compare each independently with streaming or a single ordered decoder. [T §§1–3](t-temporal-decode-deep.md)
4. **Plan GPU work before upload.** Check evaluated extents and bindings, reserve staging through retirement, then try a direct scalar blur map and two live levels. Test stable upload admission before adding more slots. [Q §§1–5](q-memory-deep.md)
5. **Carry backdrop demand through Classic runs.** Start with a pixel mask inside the original canvas. Preserve external casters and full readers. Test interleaved 3D covers only after beating simple aperture and partial-cover checks. [O §§3,5,7](o-hidden-deep.md)
6. **Seal one complete video track for sound revisions.** Bind immutable bytes, input evidence, actual provider and ordered samples at commit. Compare serial remuxes before concurrent language versions or speculative encoding. [U §§1–5](u-export-deep.md) · [S §§8–9](s-preview-precompute-deep.md)
7. **Share sparse disk inventories across paint and edit carry.** Compare gesture deferral and positive-only probes before deferred validation across revisions. Keep membership separate from permission to reuse pixels. [V §§3–4](v-tiny-opts.md) · [P §6](p-dag-deep.md)

## What changes from the prior synthesis

- **Count refusals before cache lookup.** Cheap keys and one producer per key can coexist with lost holds. Four placements per level over seven levels need 38,228 visits against 20,000. Five repeated four-port stages need 1,364 against 1,024. [P §§2–3](p-dag-deep.md)
- **Retire the 99/113 direct-draw claim.** Those were collapse switches. Runtime vetoes and parent-only shutter motion need fresh controls. FilmMatch removal timed a different workload. Assign zero skip credit while reads, state or error clearing remain obligatory. [O](o-hidden-deep.md)
- **Queue priority cannot rescue refused work.** A paused export may block cache-first playback indefinitely. At 120 inputs/s and 20 ms latency, measure freshness at the last reversible selection and report optical overtakes and freezes separately. Keep any zero-flash failure visible. [S §§1,7](s-preview-precompute-deep.md)
- **Idle packet eligibility can be zero even with ample time.** The prototype rejects existing kept caches and private entries with file reads. Successful hardware sessions may also leave no reusable history. Count actual donors before forecasting click savings. [S §8](s-preview-precompute-deep.md) · [U §§1–2](u-export-deep.md)
- **A first JIT match cannot prove safe retry.** Interpreter and compiled stores can diverge before a late trap. Keep unknown guests ordered. Verify state, fuel and cold cost before accelerating surviving calls. [R §§1,7](r-compiler-deep.md)

## Second-order risks

- Equal pixels can acquire different dependencies. Switch a guard from A to equal B, evict both, then change B. Every reused parent must follow B. A correct outer miss can still consume a stale inner hit. [P §§4,6](p-dag-deep.md)
- A borrowed buffer can evict tomorrow’s hit. CPU eviction can break GPU upload identity. Purged staging can overlap a new allocation and queue copy until callbacks finish. Hard links can consume full quota and evict donors. [Q §§2,5](q-memory-deep.md) · [V §4](v-tiny-opts.md)
- Cropping can drop a shadow caster. Removing a depth tie can reorder survivors. Equal PTS can identify different pictures. Preserve original coordinates, insertion order, selected emissions and external calls. [O §§5,7](o-hidden-deep.md) · [T §§1–2](t-temporal-decode-deep.md)
- Optional plane writes can crowd out a complete track. Separately sorted quality tails can hide an 18-point loss at the same instant. Pair decoded frames by presentation time and test sliding rate limits and GOP tails. [U §§2–4](u-export-deep.md)

## Modelled gains by regime

Each row is an independent sensitivity test. For exposed fraction f, local speed k and added elapsed fraction h, speed is 1 / (1 − f + f/k + h). Use remaining work after current hits, overlap and drain. No measured prevalence supports a blended forecast.

| Regime and control | Conditional result | Limiting case |
|---|---|---|
| Shared trim, RAM invalidation only [V §1](v-tiny-opts.md) | 18.28→1.70 ms, **10.75×** at 1 ns/test | **2.63×** with 10 ms other work. First changed pixel unmeasured. |
| Cache-first start during running export [S §1](s-preview-precompute-deep.md) | 6 s remaining plus 11 fills, 6.22→0.25 s, **24.9×** | Warm **1×**. An indefinite pause is a progress failure. |
| Cold held CPU PNG [P §2](p-dag-deep.md) | 60→1 representative, 2% overhead, **1.38×** at 30% exposed or **15.11×** at 97% | Ten representatives at 97% give **4.72×**. All writes remain. |
| Visible guest over static blur, corrected CPU control [R §1](r-compiler-deep.md) | 300→1 prefix, 1.5% cost, **2.14×** at 55% exposed or **17.18×** at 96% | Guest runs every time. Already shared inputs earn zero. |
| Sparse Classic shadows [O §1](o-hidden-deep.md) | **1.41×** at 40% exposed and 4× local, **12.50×** at 96% and 32× local, 1% cost | With 10 fixed units plus max(90 render, 85 encode), deleting render caps speed at **1.053×**. |
| Fine motion blur or alternating UHD AVC [T §§1,3](t-temporal-decode-deep.md) | Flow **3.85×** at 80% exposed, 16× local, 1% cost. AVC **2.27×** at 65%, 9.3× local, 2% cost | Default flow often has no duplicates. AVC **1.07×** at 10% exposed. |
| GPU blur [Q §§1,3](q-memory-deep.md) | **1.16×** at 30% exposed, 2× local, 1% cost | Separate **8.70×** recovery assumes 59 later frames wrongly stay on CPU. Zero tail gain if fallback is local. |
| First click after idle work [S §8](s-preview-precompute-deep.md) | Retaining a valid 12 s hit on a 40 s job with 0.5 s checks gives **1.40×** | Screening out a doomed 3 s attempt gives **1×** at click absent contention. |
| Seed plus two sound revisions [U §1](u-export-deep.md) | Sealed hardware 42+8+8 = 58 vs software replay 116, **2.00×** vs best existing route | Repeated hardware costs 120. With no revision sealing costs 42 vs 40. |

Count each avoided producer once across holds, prefix sharing, copies and prework. Report peak bytes and avoided failures separately. Include seeds, misses, refusals, wasted work and verification in summed paired waits. Never multiply rows.

## Ranked next experiments and kill tests

1. **Can the reference and cache be trusted?** Test a silent insertion that renumbers a parent, reference-only slider edits, ABI 1 time, guest failure→retry, the same particle map in both slots and equal-PTS pictures. Replay all 15 edits and ≥512 histories through undo/restart against two fresh bypasses. One false hit, missed read, changed error or unstable reference blocks that class. [P](p-dag-deep.md) · [R](r-compiler-deep.md) · [V](v-tiny-opts.md) · [T](t-temporal-decode-deep.md)
2. **Does Play reach a clean second?** Acknowledge pause with 11 cold frames, then resume under audio and two panes. Drop the slot if no stall reproduces, export slows >2%, or any underrun, stale selection or hang appears. [S §1](s-preview-precompute-deep.md)
3. **Which thresholds increase wait?** Run small tests 1–3 alongside nesting levels 6/7, Set Channels stages 4/5 and untrimmed non-adjustment UHD Compound Blur 4.0→4.1→4.0. The padded binding crosses 128 MiB by 32 KiB. Count refused keys, actual representatives and later backend switches. Drop general memoization below 1.15× or if a static certificate wins. [P](p-dag-deep.md) · [Q](q-memory-deep.md)
4. **Is repeated native work still exposed?** Count blur starts under a changing ABI 2 guest. In 16-step matte Timewarp require 96→6 plan images, 64→4 uploads and all 32 external calls. Kill on existing sharing, changed bits or no peak benefit for Timewarp. [R §1](r-compiler-deep.md) · [T §2](t-temporal-decode-deep.md)
5. **Does a larger planner beat local fixes?** Compare protected AVC lookahead with batching, and pixel masks with simple covers. Require ≥10% additional wait saved in each of two regimes for a general graph. A 426→352 feed reduction models only 2.8% extra wall saving. [T §1](t-temporal-decode-deep.md) · [O](o-hidden-deep.md)
6. **Which seed wins the session?** Compare Software, Auto and forced Hardware across ≥20 projects. Require ≥10% session saving, ≥2× revision geometric mean, worst ≥0.95×, skew <15 ms and clean seeks. In 500 consecutive histories stop broad prework below 10% aggregate saving or 15% of edits helped. [U §1](u-export-deep.md) · [S](s-preview-precompute-deep.md)

**Promotion follows the [factory gates](FACTORY-SYNTHESIS.md#next-coding-phases-and-stop-rules).** Use ≥18 timelines, ≥5 balanced paired blocks and ≥100 events per interactive stratum. Verify tracing preserves dispatch and time untraced through close. Require clustered 95% upper time ratios ≤0.90 on delivery targets and ≤1.02 on dense controls, ≥20% better interactive p95 or ≥15% lower peak for those respective goals. Claim 10× only with a lower bound ≥10× against a named shipping control.
