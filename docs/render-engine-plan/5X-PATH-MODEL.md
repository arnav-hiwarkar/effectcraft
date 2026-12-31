# Where can a cold export reach 5×?

**Only the historical title PNG fixture clears the point target.** Sparse AVC and unusually encoder-bound hardware jobs have conditional paths. No general cold 5× or 10× result exists. This is a research plan for `arnav-hiwarkar/effectcraft` at `10wh/all` (`5c8932061c`). No new timings.

## Denominator and arithmetic

Claim against pinned v0.27.1, also report incremental gain against stock `5c8932061c`. Cold spans launch through publication and exit with empty application stores, no prior render, idle fill or cached delivery. In-job holds count. Match input, machine, output intent, quality, bytes budget and duration. **MEASURED** below means historical on the named path. **HELD** earns zero credit. **UNPROVEN** means a required local speed, including any transfer from an isolated bench. **MODELLED** means conditional arithmetic.

Normalize exposed wall to 100. D/R/C/E/M = source decode / composite / convert and pack / compress / fixed remainder including startup, audio, mux, writes and drain. Each term is share divided by **one net stage factor**. Bare terms stay unchanged. Charge checks, transfers and retries to those factors. With historical anchor k, speed = k·100/new time, so 5× requires ≤20k units. Use exclusive critical-path spans. For pipelined frames replace concurrent spans with the slower lane after each change plus fill/drain once. Refit on traces if hidden work becomes exposed. Never add busy times, multiply competing codecs or credit a skipped frame twice. [Amdahl background](https://www.cs.cornell.edu/~bindel/nmds/Numerical-Methods-for-Data-Science.pdf#page=95)

**All shares are assumptions.** Unmarked rows start at release wall (k = 1). † uses the same fixture's historical fast wall, with MEASURED k versus release. B transfers 55.3% encode from a separate 11.24 s run, splits the plan's 34.7% draw/pack and 10% fixed. E allocates the plan's optimistic 25% remaining saving to draw/pack. Neither split was profiled. [Stack estimate](ESTIMATE-4301-STACK.md) · [Wall vs CPU audit](factory/g-export-map.md)

For the other rows these are sensitivity inputs chosen here from the [export stage map](factory/g-export-map.md) and [GPU placement analysis](gpu-placement.md). A stresses repeated draws, C/D unique filters and growing surface traffic, F deep planes, G/H dominant compression, I long-GOP reads. No representative distribution is known. All **divisors UNPROVEN** in-job, all **results MODELLED** optimistic scenarios, not physical bounds.

| Cold job | Assumed D/R/C/E/M % | Whole job vs release | 5× reachable? · single constraint |
|---|---|---|---|
| A · sparse titles/text, AVC 1080p | 0/80/5/12/3 | 100/(0 + 80/10 + 5/3 + 12/2.9 + 3) = **5.95×** | Conditional · exact hold coverage |
| B · mixed demo, AVC 1080p † | 2/28/6.7/55.3/8 | 1.55·100/(2 + 28/1.6 + 6.7/1.6 + 55.3/3 + 8) = **3.09×** | No · residual draw + pack |
| C · visible blur/glow, AVC 1080p | 3/65/7/20/5 | 100/(3 + 65/4 + 7/2 + 20/2.9 + 5) = **2.89×** | No · full-frame filtering |
| D · dense AVC 4K | 4/68/10/13/5 | 100/(4 + 68/3 + 10/2 + 13/2.9 + 5) = **2.43×** | No · surface bandwidth |
| E · title PNG † | 0/40/10/30/20 | 5.92·100/(0 + 40/2 + 10/2 + 30 + 20) = **7.89×** | Yes on historical fixture · file writes |
| F · ProRes 4444 + alpha | 3/35/17/40/5 | 100/(3 + 35/3 + 17/2 + 40/4.5 + 5) = **2.70×** | No · unique RGBA renders |
| G1 · software HEVC | 2/12/6/77/3 | 100/(2 + 12/3 + 6/2 + 77/6.2 + 3) = **4.10×** | No · encoder throughput |
| G2 · software AV1 | 2/12/6/77/3 | 100/(2 + 12/3 + 6/2 + 77/3.2 + 3) = **2.77×** | No · encoder throughput |
| H · encode-heavy AVC, Mac VT / NVENC / QSV / AMF | 1/10/5/82/2 | 100/(1 + 10/2 + 5/2 + 82/10 + 2) = **5.35×** | Conditional · quality-matched hardware throughput |
| I · source-heavy AVC | 70/10/5/10/5 | 100/(70/2 + 10/2 + 5/2 + 10/2.9 + 5) = **1.96×** | No · seek and discard cost |

**Break-even tests (MODELLED, other terms fixed).** A needs R ≥7.15× (about 86% of draw cost avoided if free to skip). Without faster compression A takes 24.67 units. B needs ≤31 units, yet D+R+C+M alone cost 31.69. With E at 3×, combined draw/pack must exceed 13.5×. C/D need roughly 41×/45× rendering alone or simultaneous cuts to transfers and encoding. F still costs 25.39 even with free drawing. G needs E ≥9.625× for either codec. H needs E ≥8.64× including handoff, with only 1.3 units of slack at 10×. I needs D ≥17.28× or a different access pattern. Reprofile after changing the bottleneck.

## What has to run by default

Native paths, environment unset. The [switch implementation](../../crates/export/src/switch.rs) makes `Exact::on()` opt-in and `allowed()` opt-out. Individual settings override `EFFECTCRAFT_TESSERA`. Qualify narrowly per path. A global switch, private patch or forced helper cannot substantiate a shipping claim. Each row needs **all** its credited levers, or a newly measured replacement.

| Jobs | Default required and state at pin | Risk of promotion |
|---|---|---|
| A, E | Automatic exact holds across batches and sparse packing. [Pipeline](../../crates/export/src/pipeline.rs) allows eligible keyed holds today. Extended Holds and Tiles are off. [PNG cycle](../../crates/export/src/lib.rs) is off. E still writes every file. A also needs the AVC gain below. | Stale glyphs, matte or expression dependencies, skipped files |
| B, C, D | Automatic eligible GPU compositing, resident blur/glow and packed handoff. [Pipeline](../../crates/export/src/pipeline.rs) branches on accelerator and renderer. EffectPlan is off, [direct blur map](../../crates/gpu/src/context.rs) requires `EFFECTCRAFT_GPU_DIRECT_BLUR_MAP=1`. Neither proves full fusion. | Halo seams, precision drift, readback stalls and device exhaustion |
| A–D, F, G, I | Ship qualified fast software encoders in the normal build. [Stock lock](../../patches/README-10wh.md) excludes the benchmark patch. [Linux software helpers](../../crates/host/src/hardware/software.rs) require installation/selection. [Encoder priors](../../crates/export/src/encode/priors.rs) opt in separately. | First-GOP quality, bitrate debt, reorder and drain errors |
| F | Deep GPU pack and safe parallel slices. [GPU_MASTER](../../crates/export/src/pipeline/master.rs) allowed for eligible deep, unscaled progressive jobs. [ProResSlices](../../crates/export/src/encode.rs) off. | Lost alpha, wrong chroma, dirty final row |
| G, H, I | Automatic draw and packed input on eligible misses. [Pipeline](../../crates/export/src/pipeline.rs) selects per job. [Hardware input](../../crates/export/src/hardware.rs) may still copy. No guaranteed resident route. | Range errors, staging copies, queue pressure |
| H | [Native Auto](../../crates/host/src/hardware/automatic.rs) discovery on unless disabled via `EFFECTCRAFT_AUTO_HARDWARE`. Needs bundled helper and qualified calibration per device. No assumed winning row. | Silent software substitution, driver drift or poorer rate control |
| I | Automatic ordered reads and bounded seek coalescing. [Process hardware decode](../../crates/media/src/craft_source/hardware/process.rs) needs explicit `EFFECTCRAFT_HW_DECODE` selection. Keep off pending proof. | Wrong PTS, stale surfaces and wasted preroll |

Across all jobs require bounded admission. [Extra memory governor](../../crates/export/src/admission.rs) is opt-in via `EFFECTCRAFT_EXPORT_MEMORY_GOVERNOR=1` and may throttle throughput. [GOP_RAM](../../crates/export/src/gop.rs) is opt-in. Keep experimental GOP reuse and parallelism off. Existing in-process holds are separate.

## Proof protocol

Proposed preregistration extending [EVERYTHING §§5.1–5.4](EVERYTHING.md). All thresholds below are **decision rules**, never measured gains. Freeze hashes, eligibility, device/driver, build flags, thread count, power mode, cache policy, endpoints and exclusions before opening blind inputs.

| Decision | Required evidence, cumulative |
|---|---|
| Merge | Compare against parent defaults on 29 regression scenes (9 regimes × 3 short/long/adversarial cases + reveal and one-hole controls). Run correctness with lever both ways. Default wall geometric mean ≤1.02 times parent and every scene median ≤1.05 times parent. Unqualified experiments stay isolated and off. |
| Default-on | Add 34 discovery scenes (9 × 3 distinct projects + 7 controls covering motion, noise, fine type, deep colour, long GOP, audio and 3D). Run 60/300-frame windows and full jobs. Require applicable lever floors below versus same build disabled, lower 95% whole-job speed bound ≥1.00 on target, every other regime median wall ≤1.02 times control, worst scene ≤1.05. Repeat with all proposed defaults together. |
| Claim | Add ≥15 independent blind full projects per claimed regime × codec × device class, 5 each short (<10 s), medium (10–60 s), long (>60 s), including ≥5 with audio where supported. On **blind shipping defaults** require lower 95% bound ≥5.00× vs release for both equal-project geometric mean speed and ratio of summed waits in each advertised cell. Include all preeligible declines and fallbacks. Publish coverage over all screened jobs. No extrapolation to a general mix. |

- **Timing.** Resolve release pin (ledger `2a24a6de4`) before testing. Run ≥5 randomized ABBA/BAAB blocks per project and contrast (≥20 fresh launches). Record OS/driver caches. Replace entire noisy blocks for external swap, steal >3% or control drift >5%, retaining logs. Candidate failures, induced swapping and timeouts fail. Reject traces changing dispatch or costing >2%. For each project take median block ratio of summed A/B waits, report worst too. For summed waits use equal block counts per project. Resample projects within duration strata with all paired observations, 10,000 bootstrap replicates, two-sided percentile interval [2.5%, 97.5%]. Frames are correlated. [Benchmark uncertainty](https://kar.kent.ac.uk/33611/45/p63-kaliber.pdf)
- **Correctness veto at every stage.** One wrong, missing, repeated out of order or stale frame, audio sample error, wrong destination or unreported fallback fails. Independently decode every frame, compare count, order, rational PTS/DTS against declared reorder plan, duration, priming, trimmed PCM for unchanged audio, colour tags, range, depth, alpha and seeks across every cut. Require identical full-file SHA-256 for deterministic PNGs, identical packets for exact codec paths or predeclared bit-exact native planes for lossless repacks. Compare pre-encode planes to the reference even on lossy routes. No metric forgives wrong content.
- **Changed lossy codec.** Same source planes, cadence, profile, chroma, GOP and caps. ≥4 overlapping rate points per clip plus a withheld midpoint, no extrapolation. At matched video bytes (±1%, total file ≤+1%) require ΔVMAF ≥−1.0 and ΔSSIM ≥−0.002 per clip at every point. Pin metric model, transfer and viewing transform. Worst clip BD-rate at equal quality ≤+2% on both curves (Main10 ≤+1%). Reject non-overlap, invalid metric domains or pass/fail reversal after adding midpoint. Check first GOP and text crops separately against the same metric floors. Alpha always exact.
- **Resources.** Compare concurrent peak host + helpers + unique device allocations, shared pages once. Require ≤105% of control and ≤4 GiB at 1080p or ≤8 GiB at 4K, demo host RSS ≤1,200 MB. Under a 2 GiB configured limit require bounded completion or explicit preflight refusal, zero OOM. During export replay ≥1,000 scrub inputs per group, p95 input-to-changed-pixel ≤103% of control, interruption p95 ≤50 ms, zero stale displays or underruns.
- **Honesty and faults.** Force HW and SW separately for every provider, with and without a device. HW must prove physical execution or fail explicitly, SW must use zero hardware encoder sessions. Auto alone may retry with reason and full wall cost. Require 100% JSON receipts including hashes, flags, requested/actual provider, device, driver, helper, calibration, concrete settings, attempt chain, refusal, frames, bytes, quality, peak and ≥98% accounted wall. Reject missing, stale, forged or conflicting records. Inject disk-full mid-write and at finalization, cancellation, helper death, missing media, cache edits, odd 1919×1079, alpha edges and 10-bit ramps. Require correct output or declared unsupported refusal, no silent crop/downcast, zero damaged prior files or partial publications. A refusal never counts as a timed success.

## Stop rules

Use paired **median project whole-job speed** on the target set versus lever disabled unless specified. Ablate each lever separately. Any correctness veto disables the offending route immediately and voids its claim. A missed floor holds the lever off, removes its model credit and requires a new preregistered run before promotion.

| Lever | Minimum to keep |
|---|---|
| Holds / PNG cycles / sparse tiles, each | ≥1.10× each, 100% dirty recall, ≤2% missed eligible duration, zero false hits |
| Resident filters / effect planning / packed conversion / ProRes slices, each | ≥1.10× each including transfers, zero unaccounted device crossings |
| Software codec patch or preset per codec | ≥1.50× encoder and ≥1.10× whole at quality gates. Drop losing presets |
| VT, NVENC, QSV, AMF separately | ≥1.50× encoder and ≥1.30× whole vs qualified patched SW at quality gates. Remove failing calibration row from Auto |
| Seek scheduling / HW decode / GOP reuse or parallelism, each | ≥1.30× whole. MEASURED HW decode 1.069× and slower GOP trials fail. Keep off |
| Persistent repeat/edit reuse | HELD even at 36.9× unchanged, 7/15 edited cases wrong. Require 15/15 clean replays plus ≥64 histories in each of 8 families (undo, tick, source, matte, expression, eviction, torn write, restart), zero false hits, ≥1.30× seed-inclusive median. Always exclude from cold |
| Governor / pools | ≥10% pressured RSS cut at ≤2% wall cost. Hold tuning on miss, retain safety caps |

## External checks on assumptions

Hardware settings trade throughput against quality. Test Apple's speed hint, NVIDIA generation and preset, Intel Target Usage and AMD quality mode separately. Vendor fps cannot price EffectCraft transfers or guarantee equal size. [VideoToolbox](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_prioritizeencodingspeedoverquality) · [NVENC throughput tables](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-application-note/) · [Intel Quick Sync guide](https://www.intel.com/content/dam/develop/external/us/en/documents/intel-media-developers-guide.pdf#page=63) · [AMD AMF settings](https://github.com/GPUOpen-LibrariesAndSDKs/AMF/wiki/Recommended-FFmpeg-Encoder-Settings)

Sweep presets at matched payload. Faster x264 can shrink a fixed-CRF file while losing quality, x265 trades search for speed and higher SVT-AV1 preset numbers favor throughput. These are comparison controls. [x264 developer discussion](https://mailman.videolan.org/pipermail/x264-devel/2016-November/011848.html) · [x265 presets](https://x265.readthedocs.io/en/master/presets.html) · [SVT-AV1 guidance](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/86f65ac69316be2299502a629dcd3cf294b85ee5/Docs/CommonQuestions.md)

GPU compositing should minimize CPU/GPU transfers and unnecessary pixels. Measure upload through readback and codec handoff before assigning a gain. [Apple Core Image performance guide](https://developer.apple.com/library/archive/documentation/GraphicsImaging/Conceptual/CoreImaging/ci_performance/ci_performance.html)

## Evidence ledger

Historical results from [fork synthesis](EVERYTHING.md), [stack estimate](ESTIMATE-4301-STACK.md), [export audit](factory/g-export-map.md) and [Y2 limitations](FACTORY-NEXT.md). Demo peak memory **MEASURED 3,876 → 1,121 MB**. No paired current-head claim. Ceilings below use only the scenarios above.

| Regime | MEASURED today (historical scope) | MODELLED ceiling | 5× cold? | Missing proof |
|---|---|---|---|---|
| A · title AVC | No clean paired title AVC figure | 5.95× | Conditional | Hold coverage and matched AVC |
| B · demo | Whole 1.50× PNG, 1.55× AVC. AVC 2.9× patched bench only | 2.0–3.1× | No | New draw/pack and serial reductions |
| C · visible FX | ~1.45× uncovered AVC screen | 2.89× | No | Sustained visible filter savings |
| D · 4K dense | None established | 2.43× | No | Fewer surface passes and transfers |
| E · PNG | Title 3.020 → 0.510 s, 5.92× reported byte-identical | Title 6.2–7.9×, dense 1.5–1.8× | Title fixture yes, dense no | Full hashes and blind title corpus |
| F · ProRes alpha | ProRes 4.5× patched bench, no alpha job proof | 2.70× | No | Deep pack and exact alpha together |
| G · HEVC / AV1 | 3.5–6.2× / 3.2× patched benches only | 4.10× / 2.77× | No | Faster shipping codecs at parity |
| H · hardware | VT 10.7–17.2× encoder, lost 1.17–4.59 dB, **unequal quality** | 5.35× | Conditional | Physical per-device matched curves and exposed share |
| I · decode-heavy | HW decode 1.069× trial | 1.96× | No | Eliminate redundant seeks and discarded frames |
