# How much faster could 10WH get with #4301?

**Arnav, I’d plan around 2–3× for a cold demo video and 6–8× for the strongest title PNG case, both versus 0.27.1.**
The extra gain over the historical fast fork in those scenarios is **1.3–2.0× and 1.05–1.3×**, respectively.
**10×** needs unusually avoidable work. **30×** is plausible for an almost unchanged delivery with verified video already available.
The biggest change to our priorities is to find expensive work that contributes no pixels, including work for a preview the user has already abandoned.

## How to read the estimates

**Measured** means historical results on the named workload. **Modelled** means conditional arithmetic. The integrated fork, eligibility across real projects and new stage speeds remain **unmeasured**. The ranges describe scenarios. If nothing qualifies, expect 1× or a regression.

Cold means a fresh process through final writes, empty application caches, no idle fill, same scene, machine and output settings. Assume four CPU cores for the historical fork examples, byte-identical PNGs and matched video quality, size budget, colour, depth and timing. No automatic hardware credit.

| Regime | Measured evidence | Modelled result and comparison |
|---|---|---|
| Cold PNG | Title 3.020 → 0.510 s, **5.92×**. Dense demo 9.94 → 6.63 s, **1.50×**. | **6.2–7.9×** title and **1.5–1.8×** dense vs 0.27.1. A duplicate-heavy grid could reach **10×** if a large enough share still repeats. |
| Cold demo H.264 | 15.09 → 9.76 s, **1.55×**. | **2.0–3.1×** vs 0.27.1 with a qualified faster encoder. Improving just the rendering in this model gives **1.05–1.15× extra**. |
| Cold graded video / visible FX | No integrated measurement. Patched HEVC **3.5–6.2×** came from other benchmarks. Stock codecs remain the default. | **1.8–2.5×** vs an untreated cold job under the assumptions below. The plan’s **2.5–4.5×** is an aggressive scenario. No measured incremental factor over today’s fork. |
| Preview during scrubbing | No paired latency result. Current pruning can leave obsolete frames running. | **1.25–2.5×** faster p95 time to first changed pixel vs current preview if stale work dominates. Near **1×** on a single uninterrupted request. |
| Repeat and edits | **36.9×** unchanged repeat in a held experiment. **7 of 15** edited cases produced wrong frames. | Against a fresh export on the same optimized build, **2–10×** for partial edits, **10–30×** for near-total reuse, about **1×** on a global change. Correctness blocks rollout. |
| Hidden-heavy | Kinahan P08, three CPU frames, 44.5–45.2 s with FilmMatch, 2.9–7.8 s without, identical PNGs. | **5.6–12.5×** on a similarly dominated slice vs running the hidden effect. Only **1.22×** on a timeline where those slices cost 20% of wall and improve 10×. |
| Peak memory | Demo **3,876 → 1,121 MB**, down **71%**. #4303 showed no memory change on Kinahan. | **0–25% less** than the fast fork under the pool assumptions below, roughly **840–1,120 MB** if they apply to demo. Under pressure, finishing within budget matters more than throughput. |

## What actually stacks under Amdahl’s law

Normalize the chosen control to 100 elapsed units. For disjoint shares, **new time = fixed + Σ(share ÷ local speedup) + new overhead**. Removed work contributes zero. **Extra speedup = 100 ÷ new time**. Multiply by a historical gain only when modelling the same job from that faster starting point.
Count only exposed time on the critical path. For concurrent render and encode, recompute the bottleneck and drain after each change. Adding their busy times or crediting overlap again inflates the answer.

1. **PNG.** Assume exact holds across batches, shared child renders, fewer copies and less compression together remove 5–25% of remaining title wall, net of checks. Then 5.92 ÷ 0.95 to 5.92 ÷ 0.75 gives **6.23–7.89×**. Dense PNG at 0–15% gives **1.50–1.76×**.
   To reach 10×, title must fall from 510 to 302 ms, saving **208 ms or 40.8%**. Even a 4× local improvement needs 54.4% of remaining time. Exclude identical frames 10WH already skips. Grid at 5.92× with mimalloc needs the same fraction.
2. **Demo AVC.** One separate run attributed **55.3% of wall** to encoding. The often-quoted 42% and 68.4% are CPU shares from different builds. Assume 55.3 exposed encode units transfer, 34.7 are render/convert and 10 are fixed.
   A net 1.5–3× encoder and 1.15–1.6× render/convert give **10 + 55.3/1.5 + 34.7/1.15 = 77.0** down to **10 + 55.3/3 + 34.7/1.6 = 50.1**. Thus **1.55 × (100/77.0 to 100/50.1) = 2.01–3.09×**.
   Free encoding alone caps the extra gain at **100/44.7 = 2.24×**. Patched codecs, helpers and hardware compete for the same slot. VideoToolbox’s 10.7–17.2× lost 1.17–4.59 dB, so it earns no matched-quality credit here.
3. **Visible grading and FX.** Assume 10 fixed, 60 rendering and 30 encoding. Speed both by 2–3× and 100 falls to 55–40 units. Approaching **4.5×** takes exceptional gains in both stages. Even **10 + 60/8 + 30/6 = 22.5** yields 4.44×. Unique moving pixels, blur and stateful effects can defeat reuse.
4. **Hidden work.** If 83–93 units disappear and opacity proof costs one, **100/(100 − 83 + 1) to 100/(100 − 93 + 1) = 5.56–12.5×**. For mixed footage, **1/(0.80 + 0.20/10) = 1.22×**. P08 was a removal diagnostic on a noisy machine. Automatic skipping on 10WH remains unmeasured.
   A concrete **10× cold** path would skip 85 hidden units, halve 12 units of remaining visible 3D work and pay 3 fixed plus 1 for proof. **100/(0 + 12/2 + 3 + 1) = 10×**. A skipped plug-in earns zero further credit for faster execution, memoization or fewer copies.
   Our own short covered-blur rerun measured **10.98× raw vs 6.09× H.264** process speedup, falling to **1.42× and 1.45×** when uncovered. That screen failed the sustained 10× test.
5. **Preview.** If cancellation at layer/sample boundaries and reusing a valid surface remove 20–60% of the wait on comparable slow interactions, **100/80 to 100/40 = 1.25–2.5×**. Measure actual p95 on replay, stale displays and time to exact idle refinement separately. A labelled draft cannot satisfy export.
6. **Iteration.** Count dirty work by cold cost, including neighbouring samples, history and forced re-encodes. Add verification, linking, audio and writes. **45 + 5 = 50** units gives **2×**, **7 + 3 = 10** gives **10×**, **1 + 2.3 = 3.3** gives **30.3×**. Start with soundtrack-only edits. A verified video hit bypasses both drawing and encoding.
   Charge idle work separately. One 100-unit seed plus one 3.3-unit repeat gives **200/103.3 = 1.94×** across two exports. Report wait from last edit as well. No representative edit-hit distribution exists yet.
7. **Memory.** If 0–50% of live peak bytes are duplicative buffers or excess concurrent jobs and half can go, peak falls 0–25%. Count host and device peaks, shared bytes once, through the last consumer. A 4K surface shrinking from 132.7 to 12.4 MB changes one allocation. Pools can increase RSS and tighter admission can slow export.

## Why we missed these, and what to change

- **We optimized for export.** Our cold tests rewarded codecs and packing. Our repeat tests rewarded delivery reuse. Neither measured cancelling a stale scrub, surviving memory pressure or sharing exact work between preview and export. #4301 stopped at PNG and missed the encoder bottleneck in turn.
- **Our fixtures selected the answers.** Titles, grids and synthetic blur exposed holds and simple opaque covers. Kinahan had **99 of 113** precomps drawn into their parent. A flattened cache misses those. Moving cameras repeatedly project cards, and only the rendered upper composition can prove the expensive layer underneath is invisible.
- **We had pieces of the solution.** 10WH already guarded required reads, reused selected children and reserved memory. We lacked a test for rendered opacity, accounting for plug-in and decoder stores, and a breakdown of camera, blur, guest execution and five or more copies per plug-in call. After S1, key construction was only ~3 ms in a 3–6 s frame.
- **Our measurements hid some wins.** Profiling could disable occlusion and prefix reuse, per-frame timing could disable holds, and stock builds missed patched codecs. #4303 matched every PNG but the same build varied by 30%. The 21% claim was withdrawn. None of the 11 stack PRs had merged by 28 December.

**Integration order.** Reuse the ideas in one dependency graph with one scheduler and memory budget. Group identical requests before dispatch. Prove full opacity on an independent rendered layer, preserve matte, expression and history reads, then optimize only visible misses with invariant 3D work, local cards, bounded plug-in copies and packed output. Recompute on uncertain dependencies.

**What would change the estimate.** Pin main and fork with stock and patched codecs, run five quiet ABBA blocks across at least 15 scenes including production 3D, scrub and low-memory cases. Check full PNG bytes, matched video quality and timing, and replay all 15 edits against fresh output. Any wrong frame vetoes reuse. Measure exposed time again after each win.

Sources include the [overview](OVERVIEW-4301.md), [master plan](MASTER-PLAN-4301.md), [issue measurements and PR audit](tentacle-issue-read.md), [cold timing breakdown](../research-astra-slow-cold-1228.md) and [covered/exposed replay](../refill-ab-corpus-verify-r0054.md).
