# Browser research (cloud, 2026-12-28 17:47-17:49 IST)
Gemini web not signed in in cloud browser, not asked. Web research done.

Big missing systems neither #4301 nor export-as-linking covers:
A. Graph compiler: IR + rewriting (algebraic simplification, CSE across precomps, constant folding, fusion beyond pointwise) + schedule search (Halide autoscheduler, Nuke Blink, Blender GPU compositor). Removes memory traffic on cold renders.
B. Retained/symbolic scene: shapes/text/masks/gradients stay vector/SDF until sink forces raster at sink resolution (Graphite). Plausibly largest cold win for motion graphics.
C. Incremental computation: per-property/per-keyframe-interval invalidation + value-based early cutoff (hash equal -> stop dirty propagation) + differential expressions (Bazel CAS reference).
D. Temporal coherence as data: motion vectors/depth/IDs/occlusion AOVs reused for reprojection, temporal accumulation, shutter integration vs N renders, preview frame-gen (DLSS vendor proof), encoder hints. Export quality-gated.
E. Multi-resolution ladder: ingest proxy/mezzanine ladder as CAS nodes, mip/tile streaming, render at sink scale (Resolve Smart Render Cache/proxy, CapCut proxy).
F. Render-graph resource mgmt: pass lifetime/aliasing, async queues, heterogeneous CPU/GPU/NPU/encoder scheduler w/ cost model + power/thermal (Frostbite FrameGraph).
G. Encoder-aware perceptual rendering: saliency/VMAF, 4:2:0-aware chroma, QP/ROI maps, film-grain synthesis, RD joint opt; delivery cache key = perceptual equivalence class (research risk, pops).
H. Distributed/remote CAS execution, straggler hedging, checkpoint/resume, determinism.
I. Color/HDR/deep: fused OCIO, no round-trips, half-float scene-linear, deep/AOV.
J. Observability: per-node GPU timestamps, trace, regression corpus budgets, cache-hit accounting.
K. Audio as DAG nodes; GPU scopes; plugin ABI zero-copy + declared footprint; playhead-velocity speculation; thumbnails/waveforms as sink queries.

Old/obsolete: whole-frame MFR as main parallelism; uncompressed RAM/disk cache; CPU row-tiles as architecture; LRU; f32 everywhere; accumulation motion blur; collapse-transforms special case; proxy/export as separate pipelines; fixed GOP/tiers; interpreter dispatch; readbacks; full-frame hashing.

Unified: no export engine — one incremental CAS DAG, every consumer a sink query with fidelity contract (preview/export/proxy/thumbnail/scopes); delivery segments + ingest as CAS nodes; one heterogeneous scheduler, export = low-priority high-fidelity query mostly done by idle speculation.
Order modelled: observability/corpus+footprints -> rewriting/fusion -> early cutoff -> ingest ladder -> retained vector -> frame-graph/scheduler -> temporal AOVs -> perceptual delivery -> remote CAS.
Sources: halide-lang.org, Foundry Blink, Blender compositor docs, graphite.art, Adobe MFR help, Olive cache issues 1519/1706, Resolve 19 manual, CapCut proxy, DLSS, FrameGraph GDC, Bazel remote caching, Netflix VMAF, OCIO, Vulkan sparse.
