# K · Effects fusion beyond #4301

**First bet — render only the filtered samples that reach the mix.** A single adjustment can touch four corners and force Bilateral Blur across every intervening pixel. At UHD the example below removes 99.21% of expensive taps on a visible, changing photo. A second opportunity survives even a completely full matte. Trace which channels reach the viewer and remove entire procedural generators whose RGB is discarded.

These are cold-render hypotheses. **No 10× timing has been demonstrated here.** Read-only inspection of local `10wh/all` at `6af25e988689732b28d013a6eaa217917693aec2` (F), upstream and fork PRs via gh, and external research. No build or benchmark. Paths below abbreviate `crates/<crate>/src/`.

## What remains after the existing wins

- [#4301 S3/S7/S12](../issue-4301.md) covers prefix reuse, residency, regions and SIMD. Keep the [master plan](../MASTER-PLAN-4301.md), [overview](../OVERVIEW-4301.md) and [PR verdict](PR-IDEAS-VERDICT.md) gates. Advance two small tests ahead of a general graph compiler. Both work on the first request without a cache hit.
- F `render/pointwise.rs:156–193,228–380,414–551` already evaluates channel ramps with intermediate rounding, handles byte alpha variants, repairs misses, indexes repeated colors and can split after a palette reduction. `render/color.rs:217–259` combines conversion and quantization. Fork [#135](https://github.com/arnav-hiwarkar/effectcraft/pull/135) and [#219](https://github.com/arnav-hiwarkar/effectcraft/pull/219) cover selected adjustment windows. Keep all enabled in the control.
- F `gpu/effects.rs:725–783` and `gpu/shaders/grade_chain.wgsl:1–21` already dispatch 2–5 supported Tint, Invert and Fill operations together. F `render/pipeline.rs:1466–1494` already avoids selected layer growth. [#4135](https://github.com/storytold/effectcraft/pull/4135) addresses rectangular GPU ROI. Neither one rectangle nor a longer grade loop solves the four-corner case.
- The [earlier 52.61× Add Grain preview probe](../../r5-gpu-effects.md) was single-worker operation time. F `effects/noise.rs:451–506` already routes eligible preview work through the region callback. [Earlier pyramid measurements](../../fix-motion-blur-pyramid.md) also have a different baseline. Recount residual work only.

## 1 · Four corners, one expensive rectangle

F `render/layers.rs:1637–1685,1714–1752,1766–1807,1941–1998` takes Coverage.rect, expands one input, runs the stack, then consumes coverage per pixel. A hole inside the rectangle still pays for the filter. F `gpu/walk.rs:726–774` has a narrow export patch path. `gpu/ops.rs:311–390` rejects Bilateral there.

**Reproducer.** CPU, 3840×2160, 8 bpc, scale 1, animated textured backdrop, Normal adjustment at 73%, no space conversion, one Bilateral at radius 6, Colorize on. Give it a hard alpha matte with four disjoint 128² corner squares flush to the canvas. Confirm exact support after placement. Change the texture every frame. Add a positive-control arm using one compact square of equal area.

F `effects/blur2.rs:28–100` steps by ceil(r/6), tests d² ≤ r²+0.5 and evaluates an exponential for each accepted tap. At r=6 there are 113 ordered taps, including clamped duplicates. The GPU has its own arithmetic in `gpu/shaders/fx_noise.wgsl:138–187`.

| Count per frame | Current rectangle | Proposed |
|---|---:|---:|
| Filter centers | 8,294,400 | 65,536 |
| Accepted taps | 937,267,200 | 7,405,568 |
| Distinct source pixels in conservative clipped input rectangles | 8,294,400 | ≤71,824 (4 × 134²) |

**126.56× fewer tap evaluations.** The coverage scan, source render, quantization, output and encoder remain. As a cheap competitor run the current filter separately on four halo-expanded crops, retaining only their interiors. That already reduces centers by 115×. Require evidence before implementing arbitrary span scheduling.

1. While producing the matte, emit exact nonzero row runs and count holes. Include antialias tails and the implicit unit exterior of inverted patches. Dispatch rectangles for compact islands, runs for thin outlines, existing dense path for fragmentation. Compare predicted cost including halo unions, scan, work imbalance and copies. [Run-length morphology](https://arxiv.org/abs/1504.01052) supplies dilation and erosion methods.
2. Pull the final centers backward separately at each stage. For Smart Blur edge modes first expand by one for Sobel even at radius zero, then by the actual filter support. For Bilateral pull the center and ordered strided disk, including clamped edge multiplicity. A preceding grade runs once per demanded input, never once per tap. Read the immutable backdrop until all affected outputs are staged.
3. First admit only finite canonical 8-bit inputs and controls, bounded intermediates, ordinary Normal mix, pure steps and exact zero coverage. Keep original post-layer quantization over the original rectangle. Prove the skipped mix is an identity, since NaN, overflow or signed zero can break it. Unknown range, stencil, unusual blend or observable expression falls back. A tiny nonzero weight still counts.
4. **Dense graphic alternative.** Erode equal-bit RGBA runs by the stencil to certify constant neighborhoods. Evaluate the real ordered kernel once per distinct constant neighborhood and broadcast, including the division and grey option. Copying the center can round differently. Process every boundary normally. Reject on grain or a one-bit gradient. This shares local neighborhoods, distinct from [B’s complete scanline recurrence](b-cache-dag.md).

## 2 · Delete the noise field even when every pixel is visible

F `render/layers.rs:1255–1265,1327–1338,2283–2290` obtains a layer buffer before the matte factor selects alpha or luminance. More directly, **unmasked Fill reads only incoming alpha** even for a full-color output (`effects/color_fx.rs:513–550`). Shadow Only similarly samples alpha (`effects/misc.rs:476–539`). Masked Fill can retain original RGB.

**Reproducer.** Animated masked plate → six-octave Fractal Noise with Cycle Evolution and Normal blending → unmasked colored Fill → moving placement. Vary both noise evolution and mask each frame. In a second case omit Fill and use the noise layer solely as an alpha track matte. Switch that consumer to Luma to restore RGB demand. In the first case change the noise blend itself to Stencil Luma so its alpha needs the noise value.

- F `effects/noise3.rs:174–205,292–302,475–483,602–605,673–709` declines the octave grids for cycling. Basic Soft Linear evaluates two time samples × two z slices × nine lattice values × six octaves = **216 logical lattice accesses per pixel**, about 1.79 billion at UHD before compiler optimizations. Ordinary eligible noncycling grids already share lattice work.
- With incoming alpha a, noise opacity p and original blend b, Normal computes noise-over alpha t = p + a × (1−p), then a′ = a × b + t × a × (1−b). The None mode uses t = p. See `color/blend.rs:376–383`. Neither needs the noise value. Preserve these operations in order, then the original alpha rounding (`raster/lib.rs:44–60`), then Fill inversion, opacity, RGB and rounding. Execute **zero octaves**. A still cheaper first test specializes just this adjacent pair.
- Carry demanded channels backward through audited stages. Straight RGB-only grades leave alpha intact. A channel-separable Gaussian can propagate alpha alone with identical padding and arithmetic. Bilateral weights read all RGBA even for alpha output. A luma key, an original-image read, shared RGBA fan-out or a second consumer can restore RGB demand. Union demands before deleting work. Never publish alpha as a complete surface.
- [#4948](https://github.com/storytold/effectcraft/pull/4948) applies this logic to Classic 3D lights. [#4448](https://github.com/storytold/effectcraft/pull/4448) reports 5.60× for sharing depth on one RTX 5090. Extend [LLVM’s demanded-element analysis](https://llvm.org/doxygen/InstCombineSimplifyDemanded_8cpp_source.html) to image operators. The new test eliminates generator arithmetic inside a visible stack.
- When RGB survives, test the cycle cliff independently. For axis-aligned unwarped noise, build bounded x-filtered rows for both evolution samples, share identical integer z slices, preserve each z interpolation, gain, cycle mix and octave sum. Admit per octave under the scratch budget so one high-frequency octave need not veto the rest. Compare against the current grid and scalar paths.

## 3 · A compiler small enough to falsify

Extend [D’s native pipeline proposal](d-wasm-compiler.md) and [OpenFX’s region and time actions](https://openfx.readthedocs.io/en/latest/Reference/ofxImageEffectActions.html). Each evaluated effect declares the following separately.

| Declaration | Required decision |
|---|---|
| Geometry and support | Output extent and origin, backward per-input runs, channel reads per live output, full grid, phase, pixel aspect, edge extension, forward affected area, time and auxiliary samples |
| Arithmetic | Ordered taps, recurrence direction and restart state, precision, alpha convention, working space, clamping, quantization points, coordinate and seed dependence |
| Observability | Original/backdrop reads, host and file access, errors, purity, in-place eligibility, allowed backends, scratch and fallback |
| Unknowns | Full inputs and channels, original execution order, no speculative reuse. A frame-local predicate cannot authorize damage across edits |

Preserve F `render/pipeline.rs:1455–1463,1508–1534,1593–1612` LUT logging, CC Composite original, effect index, time, seeds and evaluated parameters on decline. Keep physical storage separate from semantic inputs. Partial keys include grid, valid runs, planes, algorithm version and observable arithmetic. Start job-local with no durable admission.

**CPU.** Lower a few common sequences to precompiled loops. Keep tables first for exact codes. For high-diversity float footage, compare a vector loop with current bands. Follow F `raster/yuv/dispatch.rs:1–15` and [pulp](https://docs.rs/pulp/latest/pulp/) for runtime x86 V3, AArch64 NEON and scalar tails. Dispatch outside the pixel loop. Vectorize independent outputs, never reorder tap sums. Preserve scalar transcendental results or decline. No global ISA change or runtime native JIT initially.

**Resampling and color.** Fuse input conversion → grade → original halving tree → sampler → output grade → blend in authored order. Use [Halide-style rolling rows](https://halide-lang.org/docs/tutorial/lesson_08_scheduling_2.html) for reusable source texels and [GPUOpen’s local mip reduction](https://gpuopen.com/manuals/fidelityfx_sdk/techniques/single-pass-downsampler/) as scheduling precedent. F `raster/warp.rs:45–69` clamps odd tails and sums TL, TR, BL, BR before ×¼ at every level. Keep full-grid phase and existing shared reductions across poses. Never move nonlinear color across filtering, merge two resamples, or remove a rounding boundary. Save a shared intermediate if recomputation costs more.

**GPU.** Generate bounded WGSL variants from reviewed operators like [Direct2D shader linking](https://learn.microsoft.com/en-us/windows/win32/direct2d/effect-shader-linking). Separate code, uniforms and LUT bindings as in [OCIO](https://opencolorio.readthedocs.io/en/stable/api/shaders.html). Key pipelines by ordered operations, numerical mode, layouts, device/driver and generator version. Animate values through uniforms. Fingerprint actual values and LUT bytes for picture identity.
Compile asynchronously only when projected repeat savings exceed build cost. Retain F’s lazy kernel families (`gpu/context.rs:19–46`). Split at high register pressure, fan-out, incompatible reads or resource limits. Build sparse work lists on device, avoid a readback to decide. Charge pipelines, lists and scratch through fences. On compile refusal use existing kernels, on device loss retry privately. [WGSL floating-point latitude](https://www.w3.org/TR/WGSL/#floating-point-evaluation) makes exact qualification device-specific.

## 4 · Blur traps and additional experiments

- **A halo can be wrong.** F `effects/misc.rs:120–170` sums geometric radii. F `raster/blur/strips.rs:28–48,81–82,122–123` starts horizontal sums at x=0 and vertical sums at blocks of clamp(4r,32,256). Rounding retains earlier inputs. [Merged #3394](https://github.com/storytold/effectcraft/pull/3394) corrected GPU restarts. F `gpu/ops.rs:318–346` already retains prefixes for selected adjustments.
- Shadow-test CPU crops against whole rows at threshold crossings. For each pass pull back to the original restart plus its initialization window, or resume a bit-identical accumulator with entering/leaving samples. Repeat backward through all passes. A mismatch between F and full reference is a correctness investigation before rollout.
- **Compound Blur.** F `effects/blur2.rs:181–215` and `gpu/fx_noise.rs:481–497` build five levels though each output interpolates two. Bucket demanded centers by exact adjacent pair, omit globally unused levels, stream adjacent levels with a separate destination. Retain both operands even at t=1 because a+(b−a)t can differ from b. Preserve fitted map reads and padding. Test [#5407’s binding limit](https://github.com/storytold/effectcraft/pull/5407) and [#5488’s large radius](https://github.com/storytold/effectcraft/pull/5488).
- **Fractional Fast Box.** F `gpu/effects.rs:508–515` declines radii with fractional part ≥10⁻⁴. Run the two integer chains from the same padded input and combine only after all iterations as in `effects/misc.rs:88–115`. Measure avoided round trips against doubled GPU passes. Check the f64 to f32 fraction boundary.
- **Draft only.** [#1505](https://github.com/storytold/effectcraft/pull/1505) reports 1.8× median 1080p CPU speed across 60 templates for several changes together. Its 2–16× coarser grids and 1.5/255 test tolerance cannot certify exact output. Compare phase-stable downsample, blur and reconstruction on wide radii against existing strips, include temporal shimmer and edge tests. Separate draft key. No automatic final substitution.

## 5 · Multipliers by regime

**Sensitivity model, all inputs assumed.** Normalize fresh F elapsed time to 1. Let p be exposed critical-path share of the targeted work after overlap, r its remaining fraction and h incremental overhead as a fraction of old wall. Speed = 1 / (1 − p + pr + h). Refit for each scene and sink. No row stacks with another.

| Regime against F | p | r | h | Whole wait | What must be true |
|---|---:|---:|---:|---:|---|
| Four-corner CPU preview or render-only | 97% | 1.2% | 2% | **16.22×** | 0.79% centers at ~1.5× cost each, including poorer locality. Scan and setup fit h |
| Same kernel, other work visible | 70% | 1.2% | 2% | 3.05× | Same local reduction, bigger source and sink costs |
| Dense constant graphics, Bilateral | 96% | 3% | 1.5% | **11.93×** | Representatives plus boundaries cost 3%, run detection fits h |
| Cycling noise → Fill, CPU | 98% | 1.5% | 1% | **22.37×** | Alpha-only processing costs 1/67 of the procedural stage |
| Same family, heavier surviving alpha path | 95% | 5% | 1.5% | 8.89× | Even 20× local misses the goal |
| Compound Blur, middle pair only | 75% | 50% | 3% | 1.53× | Two of four similarly priced nonzero blurs remain |
| Fractional box breaking residency | 55% | 40% | 2% | 1.45× | Include both integer chains, mix, transfers and fences |
| Dense float grade, resize and color | 35% | 70% | 1% | 1.10× | Residual memory stalls shrink after current fusion |
| Already table-driven or compile-cold | 25% | 95% | 2% | 0.99× | Decline specialization |

At r=1.2% and h=2%, a 10× wait needs p ≥93.12%. In the first row a four-crop control at equal per-center cost and the same h would reach **17.12×**. Prefer it if observed. For the historical demo with 42–68% encoding, if that share stays exposed, even erasing everything else caps gains at **1.47–2.38×**. Reaching 10× from the separate 5.92× title result requires removing 40.8% of that same remaining wall. No evidence places these effects there.

## 6 · Measurement and stop rules

1. **Census first.** Join job, frame, layer, effect and attempt without enabling diagnostics that veto shortcuts. Record rectangle, covered centers, expanded union, runs, taps, flat interiors, live planes, noise mode, executed octaves, table misses, resample levels, bytes materialized, transfers, device timestamps, waits, peak host/device bytes and reasons for refusal. Include all rejected jobs in eligibility counts. Compute savings on the critical path, never from summed worker CPU.
2. **Run the smallest competitors.** F default, planner-only, four crops, sparse runs, constant neighborhoods, Noise→Fill pair, generic channel analysis, then CPU and GPU specialization independently. Hold scheduling fixed where possible. For GPU compare cold compile, warm pipelines and existing chain. Count dispatches, registers/spills, occupancy, shader cache churn and live allocations. Keep generated variants only when observed repeats repay compilation and memory within the session.
3. **Matched trials.** Pin binaries and settings per H01, main/F × stock/patched, then paired flag toggles on F. Quiet ABBA ×5 across ≥15 scenes. Reject steal >3%, drift >5% or tracing >2%. Report paired median and 95% interval by scene, p95 first changed pixel, full export including drain, render-only, cold/warm and tight-memory runs separately. Test x86 V3, ARM NEON, scalar and real discrete/integrated GPUs. No headless hardware inference.
4. **Attack the proof.** Compare two stable fresh controls, default F and forced full-grid reference. Extend `render/tests/adjustment_reach.rs:5–58` with thin moving strokes, one nonzero hole, inverted exterior, partial opacity, radius just over 6, fractional boxes, odd mip tails, block boundaries, tiny alpha, ±0, HDR, NaN, luma switch, shared source, masked Fill, missing LUT, device loss and cancellation. Compare demanded intermediate bits, complete output, PNG bytes, reads and errors. Any false skip, stale publish or budget breach disables the class.
5. **Kill early.** If perfect elimination cannot save 10% of representative waits, stop broad rollout. Retain a targeted path only for ≥10% paired whole-wait reduction on its declared cohort, ≤2% dense/export regression and no peak-budget violation. Require ≥20% p95 preview reduction for a preview claim. Drop the general scheduler unless it beats the best small path by ≥10% on additional eligible workloads. Claim 10× only where the paired lower bound clears 10× with denominators disclosed.

**Decision.** Measure sparse Normal adjustments and discarded procedural RGB first. A corpus dominated by visible WASM, Classic 3D or encoding can kill both bets immediately. Keep the counters and pursue the measured bottleneck.
