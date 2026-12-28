# EffectCraft render engine · Factory synthesis · 28 December 2026

## Verdict

**Redesign around what each consumer needs.** Give preview and delivery one way to request work, prove equivalence and reserve resources. Make a full replacement compete against the best small change.

**Start with measurement, preview freshness, memory pressure and a CPU test for invisible work.** Then optimize visible work. Test soundtrack changes against one verified video track. Keep cross-edit reuse in shadow mode, recording proposed hits while fresh renders produce the output.

**No general cold 10× is demonstrated.** Kinahan drew 99 of 113 nested compositions directly into the parent. Only three were static flattened images. #4303 matched all 60 PNGs with unchanged memory, but one build varied by 30% and the author withdrew the 21% gain. After S1, keys took about 3 ms in a 3–6 s frame. [Overview](../OVERVIEW-4301.md) · [A](a-hidden-3d.md) · [B](b-cache-dag.md)

## Process map

**Baseline key.** “0.27.1” is the historical benchmark label. The [release audit](tentacle-pr-map.md) lists v0.27.0 as stable and upstream main at `b2af70654a77`. #4301 describes older `3e98b237`. The lanes inspect local `10wh/all` at `6af25e988689`, later than the audit’s `be9eac266aef`. Upstream observations below span those dated sources. No matched current-build timings are available.

| Process | 0.27.1 benchmark / upstream evidence | 10wh/all as inspected | Proposed engine |
|---|---|---|---|
| Launch and open | Separate cold tests exposed font and offline-media delays | System probes, document repair, font scan, plug-in registration and GPU setup | Time each dependency through first correct saved view and first usable edit |
| Request and display | #784 already cancels some abandoned decodes | Queue pruning, running jobs at other times flagged, synchronous scope misses | Per-pane latest target, async scopes, audio-clock playback, pinned export |
| Evaluate scene | Repeated camera/property work on expression rigs | Shared layer snapshots, thread-local script runtime, selected specialization | Share validated property, camera, light and geometry evaluations per actual sample |
| Resolve footage | #4196 fixes delayed output tracking, #5680 warms alternating blocks | Per-source queue, selected shared reads and parked H.264 cursor | Resolve exact taps backward, feed packets forward, derive separate views |
| Mix audio | #5681 skips silent trees | Overlapping resamples can trigger seeks, audible children mix per occurrence | Share native intervals and exact child blocks, reserve playback deadlines |
| Shape, raster, mask | #5679 speeds single-polygon Fill | Converted text can traverse the frame per contour, a second polygon restores point tests | Keep paths until the first pixel read, separate coverage from paint |
| Composite and apply effects | Ordered layers, adjustment backdrops, costly hidden guest observed | Selected cuts, rectangular regions, prefixes and pointwise fusion | Prove visibility before preparation, propagate regions and channels through every reader |
| Render 3D | Classic collapse dominates Kinahan’s nesting, Advanced rebuilds shadows | Some default camera, pose and sample reuse, some full draws before crop | Keep local cards, project per view, reuse only invariant shadow inputs |
| Run plug-ins | Interpreted WASM with multiple frame copies | Pooled instances, rollback clone, staged input/output and temporal neighbors | Verify time and state, cut copies, compile only proven visible hot paths |
| Color and GPU | Float RGBA, CPU fallbacks can force round trips | Generated passes resolve 25 planes, managed SDR can return to CPU | Request specific planes, preserve rounding, price transfers through the sink |
| Cache and schedule | #4824 scan protection, #5694 byte admission, #5667 parallel groups | Holds and partial credits, picture window chosen before codec width | Group exact misses, fund pictures and encoders together through drain |
| Deliver | #4303 tests stop at PNG, release benchmarks include video | Auto trials, copy/remux, fresh encode, mux and staged writes | Verify resume or whole-track reuse, render misses, validate and publish once |
| Before Export | #4301 proposes idle refinement, no delivery timing | Work-area fill, narrow preview sharing, delivery experiment outside editor dispatch | Compare optional prework with reuse of existing results |

## Unified redo

One bounded dependency graph per active window. The graph describes values and required observations. The scheduler chooses execution order, storage, CPU or GPU, and whole frames, bands or tiles. [Design references](tentacle-search2.md) · [B](b-cache-dag.md) · [C](c-memory-gpu.md)

```mermaid
flowchart TD
  V[Viewer · playback · scopes · thumbnails] --> R[Snapshot · time · view · region · quality]
  E[Export · proxies · optional idle work] --> R
  R --> D[Resolve verified hits and remaining obligations]
  D -->|Missing values and required reads| G[Expand spatial and temporal dependencies]
  G --> S[Group equal requests and reserve a complete step]
  S --> I[Evaluate · decode · shape · build geometry]
  I --> P[Raster · mask · effects · 3D · composite · color]
  P --> Q[Validate immutable results and read records]
  D -->|Verified results| Q
  Q --> T[Recheck viewer ticket and present]
  Q --> W[Pack or reuse video · audio · mux · verify · publish]
```

1. **Separate consumer, value and attempt.** A pane sequence or pinned job owns demand. A versioned operation plus ordered inputs identifies a value. A fresh attempt and device generation own resources. Priority and residency never determine pixel equality.
2. **Prove the requested value.** Bind actual source bytes, external assets, branch reads, time maps, fields, shutter weights, seeds, history, grid, filter support, alpha, color, precision and observable backend or quality differences. Hashes find candidates. Verify exact descriptors and required reads. Draft cannot satisfy final.
3. **Propagate changes forward and demand backward.** Union old and new time spans and swept bounds. Revalidate even outside predicted damage. Stop only at an unchanged value the consumer actually reads. Unknown support needs full input. Unknown state or reads require ordered reference execution. A reused final frame may still owe a neighbor its pre-effect pixels.
4. **Keep progress possible.** Elect one producer for each proven equal miss. Suspend parents without blocking workers or holding partial grants. Detect cycles. Prioritize audio and visible deadlines, reserve progress for the oldest export output, then admit optional work. Cancel a producer only after its last subscriber leaves.
5. **Publish once.** Recheck inputs, ticket and completion fences before display or commit. Stage durable results privately, verify payloads and install the manifest last. On failure discard provisional output and preserve the previous destination.

## Area decisions

**[A · Compositing and 3D](a-hidden-3d.md)** — Render an independent full-frame 2D precomp once on CPU before preparing lower layers. For Normal blending on the exact grid, require finite canonical inputs and unit alpha at every placed sample before rounding. One hole restores the lower draws. Keep the cover buffer either way. Preserve matte, shadow, expression, history, file, error and state obligations. FilmMatch remains mandatory until audited.
For collapsed Classic layers preserve parent interleaving, first contributing depth, shutter order and weights. Measure camera, projection, depth of field and shading separately. Try bokeh only at needed source texels with original row arithmetic. Advanced shadow maps require identical lights, casters, cutouts and bounds.

**[B · Evaluation and cache](b-cache-dag.md)** — Count duplicate starts after existing holds and preparation. Share the smallest proven result, such as alpha for an alpha matte or layout for a paint change. Test job-local children and PNG holds across batches. Rank retention by net wait saved per reclaimable byte after validation and displacement.

**[C · Memory, CPU and GPU](c-memory-gpu.md)** — Reserve a finishable step across jobs, including decoder references, animated images, plug-ins, sampleImage, roto, scratch, display mips, staging, helpers, codec delay, audio and disk. Count each backing once through last reader, device fence and provider return. Watch OS commit and pressure. Trim idle work, narrow, serialize or refuse explicitly.
Move unique unpublished buffers, copy shared ones on write. Test a CPU-first prefix and adjacent CPU adjustments before widening GPU queues. Check binding limits, distinguish busy, out-of-memory and device loss, and retry only from a clean permitted boundary.

**[D · Effects, expressions and WASM](d-wasm-compiler.md)** — Include time in every enclosing cache key unless the plug-in is proven time-independent. Preserve script order, writes, retries and dynamic reads. Measure guest execution separately from copies, then test direct transfers with rollback. Try exact temporal histograms before retaining whole neighboring pictures. Gate compilation and bands on cold cost, fuel, state, seams and determinism.

**[E · Preview](e-preview.md)** — Supersede the prior request before lookup, even on a same-time edit or cached A→B→A reversal. Guard disk, remote and GPU returns through presentation. Poll at layers, effects, samples, bands and packet boundaries. Move scopes off the UI thread. Measure the first correct changed pixel on screen, freezes during motion and exact settle separately. Label permitted drafts and refine on release.

**[F · Decode and time](f-decode-temporal.md)** — Resolve nested remaps, fields, shutter and effect neighbors to actual presentation samples, including variable frame rate. Keep one ordered owner per source, never re-enter a locked decoder. Share native pictures while preserving precision for masked reads. Test whether a coincident masked hit drops a useful parked cursor. A repeated source ordinal permits a held composite only if every other input agrees.

**[G · Delivery](g-export-map.md)** — Prove exact file or track reuse before drawing. Start with one complete video donor and independent changed sound. Rebuild audio once continuously, account for priming and never splice AAC. Audio-reactive pictures invalidate the shortcut. Keep bitrate, capped, two-pass and unknown histories whole or fresh. Verify packet coverage, timestamps, independent decode, seeks, color and sync through final close. Respect forced settings.

## H · Precompute before the button

**[Measure survival before spending idle time](h-precompute-before-button.md).** Normal preview already fills idle time. The delivery prototype was found in tests and an example. Its cumulative allowance fits 16 UHD frames against a typical 60-frame group. A longer uncut UHD30 shot can yield zero complete groups. [Precedents and costs](tentacle-precompute.md)

1. Reuse timing data and visible waveform bins earned by normal reads. Avoid a full-track conform for peaks alone. Retain exact evaluations, glyphs, cards, masks and pure prefixes. Without a stable preset, stop at common intermediates.
2. Compare passive reuse, playhead fill, panel-open work and an explicit picture-lock master. Then test one opt-in continuous encoder on a fixed range and preset. Withhold the uncertain tail. Revalidate **every submitted input**, including lookahead and pending pictures. Restart on any changed or unknown consumed input. Never rewind to the last emitted keyframe.
3. For scattered edits, trial independently restarted uncapped constant-quality groups only after join proof. A closed group alone proves too little. Keep all packets private until verification. Separate cumulative work limits from live memory.
4. Rank by probability of surviving to actual use times marginal wait saved, less interference, eviction and energy. Start one interruptible job after 5 s quiet on external power, normal thermals and spare capacity. Cap trials at 15% CPU and 20 MB/s writes. Show coverage, quota, pause and purge. Stop on input or pressure.

## Wave 2 · Area decisions

**[I · Testing and proof](i-testing-proof.md)** — Repair one missing PNG in a GPU-enabled sequence of ≥12 frames. With no prior choice, Auto can discard two warm draws and four neighbor trials. Before log filtering, check for seven render spans versus one on the same forced compositor.
Restore the original choice only from a verified job receipt binding snapshot, range, recipe, build, renderer and device/driver. Revalidate inputs and leave existing files untouched. For fresh exports compare Auto with both forced routes on matched indices. Fix one compositor before publication.

**[J · Raster, vectors and text](j-raster-vector-text.md)** — Animate one contour after Create Masks from Text. For default closed masks, reuse zeroed full-grid A8 scratch and combine and clear only verified spans in original f32 Difference order. Separately add a second polygon to All Masks Fill. Union coverage per sample **before** averaging the four samples.
Share shaping only with exact fonts, fallback order and layout. Recheck run grouping after paint edits. Preserve winding, subpixel phase and the first sampled grid. Variable feather needs nearest distance, winning arc and original ties. Keep approximate atlases draft-only. [Earlier sweep](tentacle-text-shape-color.md)

**[K · Effects and fusion](k-effects-fusion.md)** — Compare four halo-expanded crops against one bounding box for Bilateral Blur on four corner islands. Try sparse runs only if they beat crops. Preserve every nonzero weight, ordered taps, clamped duplicates and final rounding. Running sums need their original restart state even with a halo.
For Normal cycling Fractal Noise → unmasked Fill, test skipping every octave while preserving alpha arithmetic. Check every reader first. Luma, masked Fill or shared RGB can restore demand. Keep unknown operations full and ordered. Extend fusion only when repeats repay compilation and transfers.

**[L · Scheduling and parallelism](l-scheduling-parallel.md)** — With process and stage credits sharing 512 MiB, test whether adding a 16th worker cuts 832×480 constant-quality HEVC from 15 encoders to one. Choose picture window and lane count together. Enforce both limits through reopen, fallback and drain.
Allow parallel groups with out-of-range footage only after ruling out every movie read, including temporal taps and validation. Compare fixed widths, existing shards and staggered starts before independent completion. Reserve the earliest gap, bound future packets and preserve group history, mux order and audio cadence.

**[M · Color, HDR and auxiliary passes](m-color-hdr.md)** — For a cold nested Cryptomatte pick, request the grid and one snapped tile. For Z alone, resolve ordered visibility in bands. Skip the ordinary picture only when grid, reads and errors are known. Preserve repeated-ID accumulation and four ranks per family. Keep depth wide, allow half only on exact round-trip and defer true deep EXR.
Select the OCIO correction once. Bind config, LUT and profile bytes. Preserve premultiplication, hidden RGB, interpolation and rounding. A change to SDR/PQ/HLG can alter input mapping. Return CPU-finished SDR directly to CPU sinks. Try compact CPU histogram rows before GPU scopes.

**[N · Audio, startup and I/O](n-audio-startup-io.md)** — On long container Opus/FLAC, two adjacent 48→44.1 kHz pulls can overlap by two samples and scan the unresolved suffix under lock. Bound indexing only with proven timestamps. Preserve preroll, resets, phase and required tail errors. Share native PCM across compatible pulls and pure child mixes within a pull, keeping block boundaries and ordered additions.
Time system probes, validation, offline media, fonts, plug-ins and shaders through first use. Preserve registration order and budget checks. For video-only edits test one whole AAC donor with identical PCM, blocks, configuration, history and timing. Measure new destinations and replacements separately through sync, rollback protection and close.

## Ranked multipliers by regime

Ranked by modeled upside within each family. **Measured** means historical runs. The models have different controls, unknown prevalence and no integrated result. [Stack arithmetic](../ESTIMATE-4301-STACK.md)

| Regime | Measured evidence | Model and denominator |
|---|---|---|
| Cold vs 0.27.1 · 1 title PNG | 3.020→0.510 s, **5.92×**, reported byte-identical | **6.2–7.9×** if another 5–25% disappears. 10× needs another 208 ms |
| Cold vs 0.27.1 · 2 demo AVC | 15.09→9.76 s, **1.55×** | **2.0–3.1×** with qualified 1.5–3× encode and 1.15–1.6× render/convert. Render alone adds **1.05–1.15×** |
| Cold vs 0.27.1 · 3 dense PNG | 9.94→6.63 s, **1.50×** | **1.5–1.8×** with 0–15% further savings |
| Workload 1 · hidden-heavy | Three P08 frames, FilmMatch present 44.5–45.2 s, removed 2.9–7.8 s, equal PNGs | **5.6–12.5×** vs running hidden work if 83–93% disappears for 1% proof cost. A 10× slice costing 20% of total gives **1.22×** overall |
| Workload 2 · visible FX | #5808 reports **7.38×** warm on one effect, **0.76×** on tiny cold tests | **1.8–2.5×** vs untreated video if 60% render and 30% encode each improve 2–3× |
| Workload 3 · alternating decode | Older test **15.72×** on tiny deep seeks, before current safeguards | **1.88×** vs simpler prefetch policy if 65% remains exposed and falls 4× with 2% cost. Sequential **0.99–1×** |
| Workload 4 · GPU transfers | No paired whole-job result at the lane pin | **1.004–1.16×** vs staged path for a 12→10 ms render step across 30 frames, depending on encoder delay |
| Editing 1 · seeded delivery | **36.9×** unchanged reported separately. [Ratio of sums](../../expand-edit-reuse-cost-r0102.md) **54.24×** unchanged, **1.98×** including seed | **10–30×** near-total reuse, **2–10×** partial, **~1×** global vs fresh same-build edit. Hold after **7/15** cross-build edit mismatches. Cause unresolved |
| Editing 2 · first click after idle | No paired result | **10.20×** vs passive 100 s if 95% of removable work survives, 4 s floor plus 1 s checks. With 910 s editing, **1.10×** session. No slack **1×** |
| Editing 3 · scrub | No paired presentation p95 | **1.25–2.5×** vs current same-tier p95 if 20–60% net wait disappears. Isolated edits can regress |

**Historical checks.** [Four covered frames](../../refill-ab-corpus-verify-r0054.md) reached **10.98×** median raw process speed, **8.48×** minimum and **6.09×** H.264 on a shared host. Exposed H.264 reached **1.45×**. [External unchanged-audio copy](../../refill-audio-mux-wall-r0053.md) reached **17.53×** at 60 s, **1.67×** including seed. Native qualification remains open.

### Wave 2 · Conditional models against the inspected fork

“Exposed” is the share of the named wait on the critical path. Each estimate includes the stated overhead. A faster pick, panel or resume says little about a first export.

| Request | Optimistic model | What reduces or reverses it |
|---|---|---|
| K · Cycling noise → Fill | **22.37×** at 98% exposed, 1.5% of stage left, 1% overhead | **8.89×** at 95% exposed, 5% left and 1.5% overhead |
| N · Repeated audible tree | **20.12×** WAV/light remux at 97% exposed, 100× local, 1% cost | **1.10×** video at 10% exposed, **0.99×** unique tree |
| M · First nested pick | **16.84×** at 97% exposed, 50× local, 1% cost | **2.37×** at 60% exposed. Fixed setup above 6.15% of probe work rules out 10× at 97% |
| K · Four-corner Bilateral | **16.22×** CPU render at 97% exposed, 1.2% of stage left, 2% cost | **3.05×** at 70% exposed. Simple crops could reach **17.12×** under favorable locality |
| I · One-hole PNG resume | **14.69×** for 150 ms useful work, 2,200 ms discarded, 10 ms check | **4.69×** if six discarded draws cost 100 ms each. No first-export credit |
| M · Histogram refresh | **14.45×** at 96% exposed, 50× local, 1% cost | **1.10×** on expensive input at 10% exposed |
| N · First spectrum frame at 20 s | **13.71×** for 180k→1k payloads at 5 µs each, 60 ms fixed, 5 ms checks | **2.29×** at 0.5 µs. Midpoint seeks still need roughly half the track |
| J · Converted title / multi-mask Fill | **12.50× / 10.20×** at 96% / 95% exposed, 32× / 25× local, 1% cost | Fill **2.30×** at 60% exposed. Held title **1×**. Verify the historical title enters either path |
| L · Independent groups | **11.85×** with one 160 ms render per round rotating across 16 groups | **0.96×** aligned, **1×** concentrated in one group |
| L · Recover 13 encoder lanes | **10.12×** at 98.5% exposed, 12.5× local, 0.5% cost | **2.63×** at 80% exposed, 5× local, 2% cost. Beating a weakened control only prevents a regression |
| N · Replace an equal-size file | **1.50×** storage-only if logical traffic falls from six file volumes to four at equal cost | Eliminating timed writes on the fresh-destination corpus caps the gain at **1.010×** |

**Accounting.** The 42–68% encode figures are CPU shares on different builds. The 55.3% wall assumption comes from a separate 11.24 s run. Recompute the critical path through drain. With 2% overhead even deletion needs 92% exposed for 10×. Never multiply rows or credit a skipped call twice.

**Memory** fell from 3,876 to 1,121 MB on the historical demo. Further 0–25% reduction is modelled. An avoided out-of-memory failure counts as completion. Hardware earns no matched-quality credit from the 10.7–17.2× VideoToolbox runs that lost 1.17–4.59 dB.

## PR ideas verdict

[Stack map](tentacle-pr-map.md) · [Verdict](PR-IDEAS-VERDICT.md) · [Sweeps 1](pr-sweep-1.md) / [2](pr-sweep-2.md) · [Checks 1](pr-check-1.md) / [2](pr-check-2.md) / [3](pr-check-3.md)

- **Rewrite selectively.** Of 11 conflicting #4301 drafts, seven remained open and four closed unmerged. #4311 tracks Classic 3D as an issue. Preserve the #4313 missing-read and #4315 GPU crash cases as tests.
- **Take** #5807/#4303 comparisons and counters, #4180/#5321 evaluated sharing, #4310/#4312 store coverage, #5397 visible priority, #4135/#5409 spatial demand and #4807 fidelity.
- **Adapt** #3339 nesting, #5764 damage hints, #4308/#4309 ownership, #5158 placement and #4119 compilation under the same proofs. **Reject** fixed cache fractions and batch counts, parallel rescans and allocator-first tuning. Hold fork #177/#178/#183 pending identity and real-device evidence.

## Missed bases · coverage gate

Require a positive case, an adversarial twin, proof the intended path ran and a fresh reference for each row. Missing evidence leaves that path off.

- [ ] **Production** — Synthetic holds favored simple covers. Pair collapsed moving cameras and focus pulls with a one-pixel reveal, visible/stateful guest, cross-run caster and missing nested matte file.
- [ ] **Auto and resume** — Cross 0–3 holes with 11–13 total frames. Rotate heavy neighbors and output order. Reject foreign receipts, revoked inputs and mixed renderers. Check existing files stay untouched.
- [ ] **Raster and effects** — Compare native and converted RTL text, one moving contour, font replacement, tied feather arcs and overlapping polygons. Break sparse blur with a faint bridge and alpha-only noise with a luma reader. Check intermediate bits against full-grid CPU/GPU references per backend.
- [ ] **Color and passes** — Test equal Z, five ranks, duplicate IDs, same-stamp LUT changes, tiny alpha, PQ/HLG ramps and multipart EXR. Check picks, bins, headers and Main10 low bits against a high-precision source and an 8-bit control.
- [ ] **Interaction** — Replay scheduled arrivals through fixed-time edits, reversals, two panes, scopes and audio during export. Track first correct change, exact settle, freezes, stale flashes and underruns.
- [ ] **Scheduling and pressure** — Sweep 15/16 workers, 474/476 lines, grants on/off and out-of-span video reached by a shutter. Add a second output, blocked writer, tight commit, device loss and late fence. Reconcile active draws, packets and peak bytes through release.
- [ ] **Audio and startup** — Pair early and near-end seeks, damaged tails, concurrent waveforms and conforms, silent vs audible trees and one-sample shifts. Test offline media, missing plug-ins, cold fonts and interrupted replacement of an existing file.
- [ ] **Temporal and delivery** — PNG omitted rate history and joins. Combine masked long-GOP reads, reversed variable-rate footage, a temporal read across a reused seam, audio-reactive edits and independent seeks.
- [ ] **Selection** — Winners and completed jobs hide refusals. Include unique scenes, global edits, wrong presets, abandoned sessions, unavailable devices, failed attempts and zero-hit jobs in totals.

## Next coding phases and stop rules

Keep the [fork gate offline](../../QUALITY-GATE.md). Freeze all 29 regression cases. Discover expensive cases separately, then confirm on untouched projects split by creator. Keep a fresh reference bypass.

| Phase | Build and decision |
|---|---|
| 0 · Measure | Pin release separately and main/fork × stock/patched. Pilot ≥18 scenes, ≥5 balanced ABBA/BAAB blocks each, ≥100 events per interactive stratum. Separate empty, default and warm states, Auto and forced CPU/GPU. Reject external steal >3% or drift >5%. Keep candidate failures. |
| 0 · Count attempts | Reconcile starts with selected, discarded, cancelled and failed work. Check singleton probes, actual encoder widths and second-pull suffix reads first. Reject tracing that changes dispatch or costs >2%. Time untraced through exit. |
| 1 · Prove | Run two stable bypass references per build. Replay all 15 edits plus ≥512 histories through undo/restart. Compare every proposed hit privately through reads, errors, RGBA, PNG bytes, PCM, planes, packets and publication. Require 100% dirty recall, ≤2% missed eligible duration and detection of all critical and ≥98% of all injected faults. |
| 2 · Protect foreground | Require ≥20% lower target p95, zero stale displays or added underruns, ≤2% export regression. Track saved view, usable edit, visible waveform and first uninterrupted second separately. Require ≥90% fewer suffix reads on eligible early seeks. GPU scopes must add zero readbacks and ≤5% delay to final availability. |
| 2 · Fund progress | Test joint grants against the best feasible fixed width. Require ≥5% extra gain for adaptive scheduling. Keep memory changes for ≥15% peak reduction or a reproduced OOM eliminated. Force 10,000 schedules. Any hang, starvation, leaked grant, budget breach or partial publication vetoes promotion. |
| 3 · Remove work | Test resume with zero off-demand probes. Isolate CPU cover, camera, guest, decode, raster, effects, auxiliary passes and audio. Require ≥10% less whole-job wait on the target workload. Drop grouping at one producer per key or below 1.15×. A full graph must save another ≥10% over the best local planner in two regimes. |
| 4 · Qualify delivery | Test changed sound across ≥20 projects. Require ≥2× geometric mean, worst ≥0.95×, skew <15 ms, no growth or seek failures. Test unchanged whole AAC separately at ≥1.10× on long revisions. For fresh video require helper ≥1.5× encoder and ≥1.30× overall, ≤+2% BD-rate per scene/metric at ≥4 matched points. Restrict hardware Auto to qualified devices and recipes. |
| 5 · Test prework | Start 500 consecutive consented histories in phase 0. Stop broad reuse if perfect prediction saves <10% aggregate wait or helps <15% of edited exports. Require ≥70% useful speculative CPU, ≤20% wasted writes, p95 interruption ≤50 ms and ≤3% preview regression. |
| 5 · Verify joins | Test all 256 hit masks with 1 and 8 workers on both HEVC and AV1. Record actual masks in time order. Compare standalone and joined decode to bypass and seek both sides of every seam. Any mismatch, hidden error, unsafe hit or lost destination blocks the route. |

**Promotion.** Use summed paired waits including misses, clustered by project and host session. Require the 95% upper time-ratio bound ≤0.90 for a 10% saving and ≤1.02 on dense controls. Claim 10× only with a lower speed bound ≥10× against a named shipping control. Report eligibility, worst scene, presentation latency, click-to-playable, last-edit-to-playable and session cost including seeds.
