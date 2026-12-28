# Tentacle: speculative / idle precomputation before the button

Ideas only. Question: how much export/render/encode work can be done before Export/Render is pressed, kept in back, so later work is faster?

## Verdict
Yes — this is proven product territory, not speculation about speculation. AE, Resolve, Premiere, Final Cut all do versions. The differentiator for us: they mostly precompute *preview* frames; almost nobody precomputes *delivery-encoded segments* speculatively and splices them (our export-as-linking). That is the open lane. Eligibility/waste control is the whole game: precompute only work with high reuse probability, cheap invalidation, and exact identity.

## What exists

### After Effects — Cache Frames When Idle (Speculative Preview)
- Idle delay default 8s (2–15s), renders focused comp + precomps in background, green cache marks, no playhead loss.
- Range modes: From Current Time / Around Current Time (±) / From Start of Range; Cache Range: Work Area / Work Area Extended / Entire Duration.
- Later refinement: frames already in disk cache are not re-rendered into RAM; RAM preview loads them — tier-aware speculation, don't duplicate tiers.
- Lesson: idle trigger + locality around playhead + visible cache state. Preview-only; export reuse is separate.
- Sources: https://helpx.adobe.com/africa/after-effects/desktop/render-and-export/multi-frame-rendering/multi-frame-rendering.html · https://community.adobe.com/questions-534/speculative-preview-now-available-in-18-4x37-314613

### DaVinci Resolve — Smart Render Cache + proxy/optimized ladder
- Smart Cache: background-renders demanding sections (NR, motion blur, ResolveFX, Fusion, transitions, RAW/H.264/H.265) to disk, red→blue bar, editing continues (some perf cost during generation).
- Input side separate: proxy/optimized media replace source decode; render cache stores processed output. They stack.
- Cost: cache can be 20–50GB for 30min heavy timeline (third-party estimate) — storage governor mandatory.
- Lesson: selective eligibility (only expensive nodes), stack input-ladder + output-cache, visible state.
- Sources: https://www.allavio.com/blog/davinci-resolve/faster-playback-in-davinci-resolve/ · https://www.writingwithacamera.com/Courses/Transition-to-Resolve/Optimizing-performance · https://cutsio.com/blog/best-way-to-optimize-playback-in-davinci-resolve

### Premiere — Use Previews / Smart Rendering (export reuse of pre-render)
- Preview files rendered during editing reused at export if Use Previews on; Smart Rendering copies compatible encoded data without recompression only on exact codec/size/fps match (ProRes/DNx/AVC-Intra class, not long-GOP H.264).
- Workflow: robust preview codec (ProRes 422/HQ), render whenever walking away, export matching + Use Previews → export ≈ file copy for covered ranges.
- Lesson: pre-render only pays at export if format identity matches delivery; otherwise it's decode+re-encode. This is exactly why speculative delivery-codec GOPs beat speculative preview frames for export.
- Sources: https://hardeststories.com/premiere-use-previews-vs-smart-rendering/ · https://www.provideocoalition.com/tool-tip-tuesday-for-adobe-premiere-pro-fastest-exports-ever/ · https://prprolab.com/kb/premiere-pro-smart-rendering-codec-settings-spec-sheet/

### Final Cut / general background rendering
- FCP background render starts ~0.3s after editor stops (configurable), pauses during active use, resumes idle; invalidated sections rebuilt after edit.
- Rapid trimming makes automatic rendering inefficient — speculation during churn is waste.
- Source: https://new-cinema.com/en/glossary/editing/background-rendering/

### Speculative execution research (general)
- Crom (NSDI'10): speculative precompute inside user think-time, commit on matching event; order-of-magnitude page-load gains in their experiments. Key: cloned context, commit only on exact match.
- Prefetch vs prerender economics: score = p(hit)×saved − (1−p)×waste; prerender heavy/low-probability = waste, can hurt foreground (INP +40ms example, 34% hit rate). Measure hit rate per pattern, adapt eagerness.
- Incremental/early-cutoff: dependency graph + output-equality cutoff is what makes invalidation cheap; track hit rate, early-cutoff rate, queries/edit. Unrecorded dependencies = stale wrong output.
- Sources: https://static.usenix.org/legacy/events/nsdi10/tech/full_papers/mickens-crom.pdf · https://www.frontend-performance.com/network-protocol-optimization/speculative-loading-and-prefetching/prerender-vs-prefetch-cost-trade-offs/ · https://www.mrlatte.net/en/research/2026/08/25/incremental-computation-propagation/ · https://www.engineer-atlas.dev/compilers/learn/incremental-compilation

## Scope for EffectCraft: what can be done before the button

Pipeline stages and precomputability (high→low eligibility):
1. **Ingest ladder** (on import, idle): proxy/mezzanine, thumbnails, waveforms, scene cuts, decode index, audio PCM/loudness. Near-100% reuse, edit-independent. Do first.
2. **Analysis**: motion vectors/depth/IDs, saliency, opacity/occlusion witnesses, cost census per node. Reused by preview, export, encoder hints.
3. **Static/expensive subtrees**: flattened precomps, effect prefixes, WASM outputs, Classic 3D — content-addressed, single-flight, early cutoff on edit.
4. **Preview frames around playhead/work area** (AE model): idle delay, locality, tier-aware (don't duplicate disk→RAM).
5. **Delivery segments** (our differentiator): cut-anchored closed GOPs in delivery codec, idle-encoded, packet-splice at export; audio PCM cached, AAC rebuilt once, never splice AAC. Constant-quality only; bitrate/2-pass/VBV bypass.
6. **Encoder calibration/probe**: HW device probe + quality calibration rows before export, so Auto choice is instant and honest.
7. **Export plan itself**: graph compile, schedule, eligibility census — pressing Export should be linking, not planning.

## Waste / eligibility control (the hard part)
- Score every speculative job: p(reuse before invalidation) × seconds saved − waste cost (CPU/GPU contention, battery/thermal, disk). Adapt eagerness from measured hit rate per job class; kill classes below threshold.
- Never speculate during churn (rapid trimming/scrubbing), on battery/thermal pressure, or against foreground work: strict priority interactive > visible preview > speculative > ingest; preempt/cancel fast.
- Exact identity or no reuse: content hash + header/config fingerprint; wrong frames fail. Early cutoff stops dirty propagation when recomputed output hash matches.
- One governor across RAM/disk/VRAM/speculative stores; cost-aware eviction (recompute seconds ÷ bytes), not LRU.
- Visible state (cache bar) + user control (idle delay, range, off) — AE/Resolve both ship this; trust feature.
- Measure: hit rate, wasted seconds, eligibility % of timeline, time-to-first-frame, export wall saved. Historical seed: our reuse eligibility was modelled ~1.59% for passthrough, seed savings 6.17% — eligibility measurement gates everything.

## Risks
Stale/wrong reuse (identity bugs), foreground jank, disk blowup (Resolve-scale GBs), battery/thermal complaints, format-mismatch waste (Premiere lesson), splice pops/perceptual mismatch, licence/helper for encoders.
