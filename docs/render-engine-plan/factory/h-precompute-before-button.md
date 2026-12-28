# Gaslight | Can the first export already be nearly finished?

**Test how far a single live encoder can follow an unfinished edit.** On a fixed-duration timeline with a chosen preset, the editor may still be adjusting the ending while the opening 95% is final. Feed the unchanged beginning to the real delivery encoder, stop feeding before the uncertain region and keep the session alive. At Export, prove everything already submitted and continue the same job. This could hide render **and** encode on a first delivery without a prior export, a picture-lock gesture or a splice.

**First decision costs no speculative rendering.** Replay edit histories and measure the longest safe prefix that could have finished by the click under the actual spare capacity. Compare with explicit [picture lock](g-export-map.md), reuse from previous exports alone and independent groups. If the prefix rarely survives, abandon the live session. If even perfect groups cannot cover the wait, abandon the 10× claim for that cohort.

Research only. No new benchmarks. All proposed performance figures below are **models or trial thresholds**. [Overview](../OVERVIEW-4301.md) and [master plan](../MASTER-PLAN-4301.md) report 5.92× for a title PNG and a held 36.9× repeat. [Seven of fifteen edited cases differed](../../research-astra-slow-reuse-1228.md). Neither figure estimates prework. The [export audit](g-export-map.md) identifies 42–68% encode as CPU shares on different builds. Measure elapsed bottlenecks separately.

## Why the existing experiment can miss completely

- Read-only fork check at `be9eac266aef` and `6af25e988689`. Both have the same [speculate.rs](https://github.com/arnav-hiwarkar/effectcraft/blob/be9eac266aef4a2c0f420af95b2f98b258334a21/crates/export/src/speculate.rs). I found callers in tests and `examples/idle_join.rs`, no editor dispatch. Ordinary export does not start it. The [design note](https://github.com/arnav-hiwarkar/effectcraft/blob/be9eac266aef4a2c0f420af95b2f98b258334a21/docs/tessera/proc-speculate.md) describes the handoff.
- Lines 23–30, 89–99, 426–443 and 473–524 allow up to **240** frames per group (the note says 64), yet even 16 visits share 128 Mi pixels. That fits 64 HD or **16 UHD** frames. Automatic two seconds at 30 fps (`crates/project/src/render_queue.rs:1559`) needs 60. Zero full groups on an uncut UHD30 shot. A short tail can fit. Even one 4096×2160 picture exceeds 8 Mi pixels.
- Strict software HEVC/AV1 quality only. Existing kept cache, accelerator, crop/resize and any reachable enabled effect can exclude the job. A revision change voids the ticket, a new prediction replaces it, and the 120 s clock includes preparation (lines 241–244, 334–361). A music change can discard good video.
- Separate **live bytes** from **total work**. Stream inputs through bounded windows, charge the encoder's retained pictures and spool, and limit cumulative work by measured resource tokens. Preserve independently verified children across predictions. Keep strict effect exclusions until their external reads are provable. Raising the frame cap alone buys nothing.

## Three ways to move delivery earlier

### 1. Continue a single live encode

1. Start with opt-in, fixed range, software, single pass and a stable recipe. Include total length, thread policy and any global analysis in the initial contract. Compute the earliest affected input over all edits since launch. Withhold the active shot plus backward reach of transitions, shutter, temporal effects and expression reads. A recent untouched span is only a forecast.
2. Record the ordered dependency proof of **every submitted frame**, including encoder lookahead, pending B pictures and frames with no packet yet. At revision changes, freeze intake and compare against the new snapshot. Extend only if all consumed inputs and initial conditions still match. A changed consumed frame, unknown read, expired lease or changed preset kills the entire session. Save eligible independent children. Never rewind from the last emitted keyframe.
3. For example, after feeding frames 0–899 of 1,000, an edit at 905 that reads back through a transition affecting output 895 forces restart. An isolated edit affecting 930 onward permits continuation. Test paused vs uninterrupted output at every small-fixture pause point, including zero packets out. No end-of-stream until the pinned request finishes. [x265's API](https://x265.readthedocs.io/en/master/api.html) illustrates why flushing ends reuse. Prove each native backend separately.
4. Hold private packets, bound pause time and abandon on pressure. Never serialize opaque encoder state. On click, promote the matching producer, finish the suffix, drain once and mux. If the full fixed picture is ready, seal one complete track for independent sound changes. Compare against simply starting at picture lock or opening the export panel. Charge panel dwell separately.

**Decisive control.** Compare two equal-cost edits at frame 30 and frame 930 after 900 frames have entered the encoder. The live session should lose nearly everything on the opening change. Independent groups should lose similar amounts on either change if their read windows match. This separates the value of editing order from simple edit size.

### 2. Link independent groups for scattered edits

Check verified whole files, whole tracks and exact source packet passthrough first. For remaining video, anchor groups of pictures (GOPs) to stable edits with bounded length. Use each group's same independent restart on a fresh run and on a miss. Pre-encode only proven uncapped constant-quality recipes. Keep verified groups individually in a content-addressed store. Replan on boundary moves, reuse exact children, encode uncertain joins afresh.

Require independent decode and joined equality, clean random access (initial HEVC trial IDR_N_LP), no leading or cross-boundary references, canonical headers, identical codec/build, color and sample descriptions, exact duration, decode/display ordering and seek tests. [Open GOP and lookahead](https://x265.readthedocs.io/en/master/cli.html#cmdoption-open-gop) illustrate separate hazards. Reject ambiguous CRA, VBV, capped/rated, two-pass and mixed-provider splices. No patching headers. Closed GOP alone cannot establish encoder history.

### 3. Finish the file privately

If every track, metadata field and container option is stable, pre-mux and validate a private candidate. On click revalidate the pinned manifest and destination, then publish atomically where supported. Otherwise rebuild interleave, offsets, index, timestamps and edit lists from verified packets. Count full copy, sync and close on another volume. Never prewrite the user's destination or count uncommitted bytes as delivery.

## One incremental DAG, many deadlines

Snapshot → typed action with ordered reads → immutable result with a fidelity contract → consumers. Preview, scopes, thumbnails, proxies, audio and delivery ask the same graph for different products. Query from the cheapest legal delivery downward. A linked span may still owe samples to a neighbouring miss. Group identical demands before dispatch. Let export subscribe to exact preview work.

| When | Work worth moving | What remains conditional |
|---|---|---|
| Import or relink | Pin source version, index streams, rational timestamps, sync points, preroll, rotation, color, audio delay. Piggyback hashes on necessary reads. | Avoid an extra full scan before first interaction. Missing or replaced sources must still fail strict reads. |
| Import scan | Fan one ordered decode into thumbnails, proxy/mip ladder, waveform peaks, scene-cut candidates and optional motion vectors. | Run only requested analyses. Proxies serve editing. Cuts guide scheduling. Source vectors cannot certify final flow, GOP independence or encode decisions. |
| Open or first use | Warm file pages and decoder tables, compile used shader pipelines, validate WASM and compile where supported. Probe capabilities and reuse tested calibration rows. | Key hardware by device, driver, runtime, format and tested rate/length range. Run expensive calibration only with consent and spare capacity. Uncalibrated Auto stays software. |
| Edit commit | Compile expressions, fold static values, map changed key intervals, memoize property and camera evaluation at actual sample times. | Record dynamic dependencies, time remaps, overrides, randomness, audio and other-time reads. Unknowns bypass. |
| Text and raster | Resolve font bytes, fallback, shaping, glyph outlines, paths, masks and tessellation. Retain exact local raster tiles when valuable. | Key hinting, scale, subpixel origin, transform, extent, antialiasing and halo. Rerasterize for changed sampling. |
| Effects and WASM | Prove opaque cover before spending on hidden work. Retain costly pure prefixes, verified mattes and deterministic guest results. | Preserve strict reads. Include guest binary, ABI, auxiliary inputs, seed, backdrop and time. No stateful calls, traps or unbounded speculative guest execution. |
| Classic and Advanced 3D | Retain geometry, local cards, textures, invariant transforms and proven stable shadow maps across collapsed comps. | Reproject from local data for actual camera, light, caster, depth, focus and shutter samples. Never promote velocity approximations. |
| Color and packing | Parse LUTs and profiles, compile transforms, reuse scene-linear inputs across late grades. Pack exact NV12/P010 once settings settle. | Bind LUT bytes, interpolation, transfer, gamut, matrix, range, alpha, dither and bit depth. Display tone mapping cannot stand in for master pixels. |
| During preview | Share exact decodes, evaluations, effects and planes already produced. Warm adjacent compressed pages on slack. Keep a separate scrub cursor. | Never force preview to full resolution, read back a GPU surface or extend a frame deadline solely for export. |
| Around playhead | Predict forward/reverse by velocity, loop endpoints and next cut. Cap by time to use and decode cost. On seek, detach old demands. | Near-playhead wins playback priority. For delivery prefer expensive stable material away from current changes. No known preset means stop at common intermediates. |
| Audio | Cache exact PCM, stems, resampler state and deterministic mix blocks with preroll and tails. Share waveform reads. | Recompute through filter state, sidechains and global loudness. Sound-driven picture invalidates video. Encode changed audio once continuously, signal priming/padding once. Never splice AAC. |

[Issue #4301, P08 and S8 amendment](../issue-4301.md) found covered FilmMatch dominated three frames and 99/113 precomps collapsed. Avoid that work before forecasting. [Sweep 1](pr-sweep-1.md) #5397/#4807/#5807 and [sweep 2](pr-sweep-2.md) #5764/#4180/#5150 suggest visible-first scheduling, fidelity tags, guest comparisons, interval invalidation, evaluation reuse and prompt release. These are design leads.

**Correctness rule.** Propagate damage forward through ordered active layers, masks, nested clocks, history and spatial footprints. Expand actual demand backward through all reads. Stop propagation on proven equal evaluated outputs. A clean interval is a hint. Reuse requires the requested level's complete typed identity including algorithms, loaded dependencies, external content and numerical recipe. Equal pixels cannot authorize packets. Verify leased payloads on read, revoke on mutation, quarantine corrupt entries and publish only complete current tickets.

## Make editing the hard constraint

- Priority order is audio deadlines and visible viewers, imminent playback, committed export with progress reserved, visible refinement, then optional prework. During interaction only reuse results already earned or proven spare resources. Try 3 s after commit and 5 s without playback/scrub before heavy work. Pause immediately on input. Show preset, verified coverage, paused reason, quota, pause and purge controls. No extra confirmation or delay at Export.
- Cancel by epoch at tile, layer, sample and packet boundaries. Detach stale subscribers, preserve a pinned export, stop after the last subscriber. Bound GPU submissions and isolate interruptible helpers. Refuse indivisible calls that miss interruption budgets. Never wait for a speculative worker to finish before admitting a visible frame.
- One governor reserves a whole progress step including RAM, VRAM, scratch, transfers, decoder and encoder slots, guest instances, packet drain and disk. Charge until final lease or fence, count unified memory once. Evict speculative entries first by expected saved seconds per byte. No holding partial grants while waiting.
- [Starting limits](../../research-astra-reuse-2309.md) for trials are external power, normal thermals, no memory pressure, ≤15% logical CPU and ≤20 MB/s writes. Start with one background job, no contested GPU or media slot, ≤2 GiB private disk and ≥10% volume free after reserving delivery space. Back off on rising frame times, pressure or throttling. Resume only after sustained recovery. Meter joules and write bytes.
- Rank feasible jobs by joint probability of export, matching recipe, survival, completion and residency × marginal critical seconds saved, less eviction, contention and energy costs in an explicit common budget. Recompute after each choice. For a prefix include restart risk and value of unlocking later frames. Do nothing on negative value. Never add savings for a group and its children.

## How much can disappear?

**Illustrative model.** Normalize the fastest correct same-recipe control without proactive work to 100 s, including existing passive hits. Let F be all-hit residual seconds, d the fraction of removable elapsed work still owed and H incremental verification, contention or teardown outside F. Wait = F + (100 − F)d + H. Speed = 100/wait. Recompute the resource-constrained schedule for each trace, including overlap, queues and drain. Frame count and CPU busy time are poor substitutes for d.

| Regime | F / d / H | Click wait | Model |
|---|---|---|---|
| Immediate cold, no slack | 4 / 100% / 0 | 100 s | 1.00× |
| Wrong forecast with contention | 4 / 100% / 3 | 103 s | 0.97× |
| Setup and cache warming only | 95 / 0% / 1 | 96 s | 1.04× |
| All pictures ready, encode dominates | 55 / 0% / 2 | 57 s | 1.75× |
| 3D or WASM heavy, 80% of picture work survives | 12 / 20% / 1 | 30.6 s | 3.27× |
| Continuous prefix covers 95% of removable work | 4 / 5% / 1 | 9.8 s | 10.20× |
| Scattered edits leave 15% of group work | 4 / 15% / 1 | 19.4 s | 5.15× |
| Independent soundtrack, whole video ready | 6 / 0% / 1 | 7 s | 14.29× |
| All video ready, slow copy or audio floor | 14 / 0% / 1 | 15 s | 6.67× |

**Time available is the decisive test.** At F=4 and H=1, at least 91 of 96 removable seconds must finish before click. At 0.25 equivalent foreground seconds per admitted second and 80% useful yield, that requires ≥455 admitted seconds, or ≥910 s editing at 50% duty. A 10 s settings dialog under those assumptions hides only 2 s. Measure actual throughput under limits. CPU percentage alone cannot predict it.

A 9.8 s success and a 103 s restart need ≥99.79% success to average ≤10 s across those jobs. If only 20% of baseline wait gets 10× and all else breaks even, aggregate speed is 1.22×. Report ratios of summed waits as well as per-job distributions.

For a last edit 20 s before the click, that same 9.8 s result means 120/29.8 = **4.03× from last edit**. If the session began 910 s before the click and editing time stayed unchanged, it means 1,010/919.8 = **1.10× end to end**. Include any extra editing time on the treatment side.

## Phased experiments and stop rules

1. **Trace only.** Follow [H01/S0/S8.0](../MASTER-PLAN-4301.md) on pinned builds, ≥15 scenes, quiet ABBA×5. Fix counters if tracing changes path, costs >2% or controls drift >5%. [H07's 26.81% ideal](../../expand-h07-replay-r0023.md) models prior exports on synthetic histories. First-export prework needs its own denominator.
2. **Collect 500 consecutive consented histories** with opaque identities, edit/preview times, preset changes, resource headroom and abandoned sessions. Label cold, first-after-edit, repeat and revision. Record candidate → legal → admitted → started → finished → survived → verified → used → reduced elapsed wait. Attribute every refusal, interruption, eviction and unused byte, including no-export sessions.
3. **Replay without hindsight** against passive-only, playhead, oldest stable, explicit lock, panel-open, live prefix and independent groups. Separately calculate an oracle with future edits known but real budgets. Measure prefix survival by earliest changed submitted input, lead time and restart loss. Stop broad rollout if even the oracle saves <10% aggregate wait or helps <15% of edited exports. Drop 10× wherever residual plus dirty work exceeds 10%.
4. **Prove the DAG before reuse.** [H05/H67/H23 gates](../astra2-thought-not-done.md) require the 15 failures replayed, 512 edit histories, 100% dirty recall, zero unsafe hits, ≤2% missed eligible duration. Test whole-track independent soundtrack first, ≥20 projects ×5 pairs, ≥2× geometric mean, worst ≥0.95×, skew <15 ms. Then test continuous prefix against that control. Require ≥10% incremental target wait saving over the best simpler applicable policy.
5. **Only then trial mixed delivery.** Require all 256 hit masks × 1/8 workers × HEVC/AV1, fresh-equivalent packets and decoded pictures per recipe, standalone and joined seeks, metadata, playback and quality gates. External libaom differed on 247/256 masks. One discrepancy blocks that recipe. Reject >3% cold size or >2% cold time tax. Inject stale reads, cancellation, disk full and device/helper loss. Zero stale pixels, leaks, deadlocks or partial publication.
6. **Live vetoes.** Target zero editing regression. Suspend on a reproducible slowdown, audio underrun or pressure breach. Fail trials above +3% p95 first changed pixel, +0.5 percentage points dropped frames, interruption p95/p99 above 50/150 ms, useful speculative CPU below 70% or wasted writes above 20%. Count GPU and media-engine waste separately. Require benefit ≥1.2× priced cost.
7. Report click-to-playable, panel-open-to-playable, last-edit-to-playable and full session elapsed including seeds, p50/p95, project-clustered intervals, joules, bytes and peak residence. Keep failed guesses, changed grades, abandoned exports, wrong presets, remote storage and thermal slowdowns in the totals. Never multiply by cold engine gains.

## What external evidence supports

- [After Effects Speculative Preview / Cache Frames When Idle](https://helpx.adobe.com/after-effects/desktop/render-and-export/multi-frame-rendering/multi-frame-rendering.html) defaults to eight seconds and offers playhead and range controls. [Resolve Smart Cache](https://www.imaster.org/docs/davinci-resolve-21-manual/part-2-setup-and-workflows/ch.-8-improving-performance%2C-proxies%2C-and-the-render-cache) selects costly operations. [Deliver](https://docs.imaster.org/davinci-resolve-21-manual/part-14-deliver/ch.-187-rendering-media) warns about lower-quality cached images. [CapCut](https://www.capcut.com/help/video-quality-change-after-exporting) documents proxy/preview differences. None establishes automatic delivery-ready encoding in those products.
- [Premiere](https://helpx.adobe.com/premiere/desktop/render-and-export/render-sequences-for-playback/smart-rendering-supported-formats.html) documents compatible smart-render formats. A closer precedent is Microsoft's [US 11,495,265](https://patents.justia.com/patent/11495265) and [US 11,763,851](https://patents.google.com/patent/US11763851B2/en) describing change-dependent independent chunk pre-export and assembly. Flag for counsel before productizing. These disclosures establish neither shipping behavior nor measured speed.
- [Bazel remote caching](https://bazel.build/remote/caching) separates action results from content. [Dynamic execution](https://bazel.build/remote/dynamic) races two producers and cancels one. Prefer a shared producer under editing pressure. [Rattle](https://ndmitchell.com/downloads/paper-build_scripts_with_perfect_dependencies-18_nov_2020.pdf) motivates tracking hazards when speculating across dependencies.
- [Horvitz](https://erichorvitz.com/ccfetch.htm) motivates expected utility under uncertain idle time. [ForeCache](https://dspace.mit.edu/entities/publication/645b10b0-e5a1-4b33-9114-e65c06bb1797) combines navigation and content signals. [Feedback Directed Prefetching](https://hps.ece.utexas.edu/pub/srinath_hpca07.pdf) measures accuracy, lateness and pollution. Borrow the controls and measure video outcomes independently.
