# Render speed and memory: where frame time goes, what users report, and what papers and other engines did (#4301)
State: OPEN Author: matthewdonsemail-lab Created: 2026-11-30T16:43:07Z Updated: 2026-11-30T22:12:28Z
URL: https://github.com/storytold/effectcraft/issues/4301
Labels: 

These findings were compiled on 2026-11-30.

- **Engine version:** read at upstream `storytold/effectcraft` main @ `3e98b237`. The local checkout is PR [#4170](https://github.com/storytold/effectcraft/pull/4170), branch `feat/live-project-reload`.
- **Links:** every code link points to the **main** branch. Line numbers are as of `3e98b237`.

## 0. Summary

Slow export and laggy preview come from the engine **repeating and copying work**. It is not mainly a missing-GPU problem.

| # | Problem in the engine | Evidence |
|---|---|---|
| 1 | Precomps are never cached. A nested comp is re-rendered into its own full buffer on every request. | Rendered twice if used twice, twice with frame blending, and N times per frame as a motion-blurred Advanced 3D card. |
| 2 | Every buffer is f32 RGBA (16 B/px), even at 8 bpc. | A new full canvas is allocated every frame, plus full-size buffers per matte, blurred or styled layer. Adjustment layers clone the canvas. There is no buffer pool. |
| 3 | Advanced 3D rebuilds the whole scene for every motion-blur sample. | This includes shadow maps, 2×2 SSAA, and a single-threaded texture copy. |
| 4 | WASM plug-ins run in an interpreter (wasmi) on one core. | Each call makes five or more full-frame copies. |
| 5 | Any CPU step inside a GPU frame forces a full canvas readback and re-upload. | — |
| 6 | Cache keys are rebuilt every frame by `Debug`-formatting the property tree. | — |
| 7 | Layers are composited strictly one after another. | The CPU export path launches frames in parallel with no cap. |

After Effects ([Adobe help](https://helpx.adobe.com/after-effects/using/precomposing-nesting-pre-rendering.html); Adobe patent [US 6,084,597](https://patents.google.com/patent/US6084597)) avoids problem 1 in two ways:

- **Collapse Transformations:** it moves the inner layers up into the parent comp and concatenates their transforms.
- **Caching:** it caches layers and nested comps "if worthwhile". It also renders several frames concurrently with a hashed cache ([AE SDK](https://ae-plugins.docsforadobe.dev/effect-details/compute-cache-api/)).

## 1. What users report (ArtCraft Discord #effectcraft channel, Oct–Nov 2026)

These are paraphrased from the channel, read-only.

- **Export:** a 20-second comp was estimated at **3 hours**. Another user says CPU-only Kdenlive exports about **10× faster**. Others report "renders only about 20 frames", 100% CPU with the whole PC lagging during render, and frame render time jumping from 300 ms to 15,000 ms after a change.
- **Preview:** preview lags more than After Effects even with only native effects. Third-party WASM plug-ins make it much worse. Turning on a 3D layer causes heavy lag. Adding a gradient background or a text effect triggers lag. Playback stalls while "caching frames". One user went back to a month-old version because "it lags so bad now", which points to a regression.
- **Puppet pins in nested precomps** lag; the maintainer pointed to #2516 and #2120.
- **Memory:** memory spikes when stacking effects or adding a text effect ("looks like a bug in memory management"). The community workaround is to purge caches and drop to quarter resolution.
- **Plug-in API:** a plug-in author (SaberCraft) says vector mask-path access is blocked by the WASM API, so only rasterised alpha is available.

## 2. Engine map: where frame time and memory go

### 2.1 Entry points and call chain

- **Session render:** [`crates/engine/src/session/render.rs#L9-L26`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/session/render.rs#L9-L26)
- **Viewer / RAM preview lanes:** [`crates/ui-egui/src/frames.rs`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs). `with_lane_width` is at L831. `render_job` is at L2180-2260 and picks GPU display, Auto, GPU readback, or CPU.
- **Render Queue / export:**
  - [`crates/engine/src/render_queue.rs`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/render_queue.rs): `run_items` L367 → `run_work` L389.
  - [`crates/export/src/pipeline.rs`](https://github.com/storytold/effectcraft/blob/main/crates/export/src/pipeline.rs): `map_frames_while` L205-235, with an uncapped `into_par_iter` at L214. `GPU_INFLIGHT_*` is at L21-23. `CACHE_BUDGET = 512 MiB` is at L97.
- **CPU reference renderer:**
  - [`crates/render/src/lib.rs#L1-L7`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/lib.rs#L1-L7) documents the layer order.
  - [`crates/render/src/pipeline.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs) holds the main path:
    - `comp_frame` [L617](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L617)
    - `comp_frame_cpu` [L673-733](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L673-L733)
    - `draw_comp` [L737-763](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L737-L763), which composites layers sequentially bottom to top
    - `content_buf_timed` [L1526](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L1526)
    - `run_effect_stack` [L798-941](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L798-L941)
  - [`crates/render/src/layers.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/layers.rs): `draw_layer` [L429-468](https://github.com/storytold/effectcraft/blob/main/crates/render/src/layers.rs#L429-L468).
- **GPU walk:** [`crates/gpu/src/walk.rs`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs). `render` L29, `draw_comp` L76-104, `draw_precomp` [L381-421](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L381-L421).
- **Docs:** [`docs/architecture.md`](https://github.com/storytold/effectcraft/blob/main/docs/architecture.md) (§4 Rendering L161-260, §7 Performance L788+), [`docs/gaps.md`](https://github.com/storytold/effectcraft/blob/main/docs/gaps.md) (G5, L278-286), [`ROADMAP.md`](https://github.com/storytold/effectcraft/blob/main/ROADMAP.md) (Performance at 35%, L56).

### 2.2 Precomps: no cache, re-rendered on every request

- **CPU:** the `LayerSource::Comp` branch builds a nested `Renderer` and calls `sub.comp_frame(...)`, so the nested comp is rasterised into a full comp-size buffer each time. See [`pipeline.rs#L968-L1013`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L968-L1013) (the call is at L1012).
  - With frame blending it renders twice (L1007-1009).
  - Essential Properties overrides clone the project (L988-989).
- **Cache:** the layer-cache key function returns `None` for comps, so precomps are never cached. See [`cache.rs#L927`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L927) (`key_any` L887-1019).
- **GPU:** [`walk.rs#L381-L421`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L381-L421) also re-renders the nested comp on every request.
- **Collapse Transformations exists, with limits.** `collapsed()` [L367](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L367), `collapse_into` [L397-435](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L397-L435) and `draw_collapsed` [L446-463](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L446-L463) concatenate matrices, which matches Adobe's patent. A matte, a non-Normal blend mode or Preserve Transparency still allocates a full-canvas isolation buffer (L459).
- **Advanced 3D with motion blur:** a blurred precomp card is requested again at each of 2–64 sample times. See [`three_d/adv.rs#L142-L153`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv.rs#L142-L153) and [`adv/scene.rs#L700-L714`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv/scene.rs#L700-L714). The whole nested comp therefore renders N times per frame.

### 2.3 Memory and allocation

- **Pixel type:** every buffer is `[f32;4]`, 16 B/px. See [`crates/raster/src/lib.rs#L27`](https://github.com/storytold/effectcraft/blob/main/crates/raster/src/lib.rs#L27). 8 and 16 bpc are emulated by quantising, in [`crates/render/src/color.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/color.rs). The GPU uses `Rgba32Float`, per [`crates/gpu/src/context.rs#L113`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/context.rs#L113).
- **New full-size buffers every frame:**
  - a new canvas each frame, [`pipeline.rs#L707`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L707)
  - comp-size isolation and accumulation buffers in [`layers.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/layers.rs) at L419, L477, L485, L517 and L550
  - the adjustment layer clones the whole canvas, [`layers.rs#L577-L620`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/layers.rs#L577-L620) (clone at L584)
  - footage is copied into a layer buffer at `pipeline.rs` L1073 and L1128
  - cache hits are cloned out at `pipeline.rs` L1348 and L1390
  - **There is no CPU buffer pool.**
- **Caches:**
  - **`LayerCache`:** [`crates/render/src/cache.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs). The key is an FNV hash fed `format!("{:?}")` of the property tree (`KeyHasher` L639-664). LRU eviction trims to ¾ of the budget (L375-411). Default budget is 1 GiB (L158-161).
  - **Global accountant:** [`memory.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/memory.rs).
  - **Disk cache:** [`disk_cache.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/disk_cache.rs) uses 128-bit content keys with LZ4.
  - **RAM preview:** 3 GiB (`frames.rs` L858).
  - **Export:** two caches of 512 MiB each.
  - **GPU:** texture pool of 256 MiB (`context.rs` L116, L217) and an upload budget of 1.5 GiB ([`gpu/src/memcap.rs`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/memcap.rs)).
- **Cache-key cost:** the key is rebuilt for every layer, every frame, and every motion-blur probe. See `layer_is_static` at [`pipeline.rs#L468-L477`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L468-L477).

### 2.4 3D, depth of field, motion blur

- **2D motion blur** warps one processed buffer N times. See `mb_samples` [`layers.rs#L315-L328`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/layers.rs#L315-L328). Animated shape and text sources are re-rasterised at each sub-time (L227-264).
- **Classic 3D** ([`three_d/compose.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/compose.rs)):
  - Vectors are allocated per row inside the per-pixel compositor (L623, L627).
  - The camera is re-evaluated per layer per sample (L295-310; issue #4179).
  - Depth of field is a per-layer gather blur through [`three_d/bokeh.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/bokeh.rs), with a padded copy each frame.
- **Advanced 3D** rebuilds the scene and shadow maps per sample. See [`adv.rs#L97-L203`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv.rs#L97-L203) and [`adv/scene.rs`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv/scene.rs) (`build_at` L1080-1167, shadow maps L1125). It also renders 2×2 SSAA per sample (L1019-1021) and does a sequential un-premultiplying copy of every card per sample (L274-294).

### 2.5 Effects, WASM plug-ins, GPU and CPU

- **CPU effect stacks** run one effect at a time, with a full quantise after each. See [`pipeline.rs#L931-L936`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L931-L936). Runs of GPU-capable effects are batched (L889-924).
- **GPU path:** any CPU step forces a full readback and re-upload. See [`walk.rs#L68-L74`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L68-L74).
- **WASM host:** [`crates/plugin/src/wasm.rs`](https://github.com/storytold/effectcraft/blob/main/crates/plugin/src/wasm.rs) uses the wasmi interpreter. Instances are pooled (L149-161). Per call (ABI 1, L164-201) there is:
  - a full clone kept as the error fallback ([`effects/src/plugin.rs#L705`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/plugin.rs#L705))
  - byte-by-byte single-threaded serialisation (L282-288)
  - `memory.write` (L180) and `memory.read` (L190)
  - decoding back (L299-305)

  ABI 2 adds the previous and next frames, plus a redundant `on_grid` clone ([`effects/src/plugin.rs#L280-L292`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/plugin.rs#L280-L292)). Each call runs on one core (issue #3206).
- **Parallelism and tiling:** pixel loops are rayon row-parallel. There is no tiling except the viewer ROI, and the GPU declines ROI frames ([`walk.rs#L30-L33`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L30-L33); PR #4135).

### 2.6 Related issues and PRs upstream

**Open issues:**

| Issue | Summary |
|---|---|
| #2275 | A precomp used twice is rendered twice |
| #4179 | The camera is re-evaluated per layer and per sample |
| #3731 | GPU slower than CPU on many large layers; 6.6 GB uploaded per frame |
| #3706 | The CLI renders about 3.5× slower than the GUI |
| #4036 | PSD precomps cause 773 GB of disk reads |
| #4298 | RAM is unbounded during render |
| #4171 | Frame caching is much slower in 0.25.1 |
| #4185 | Inactive comp tabs keep caching |
| #3206 | wasmtime and multi-core WASM |
| #2871 | Composition Profiler |
| #2392 | Export render and encode run serially |
| #897 | GPU export runs out of memory |
| #4079 | GPU memory grows during a long Render Queue job |
| #2240 | 90 minutes for a 50-second 1080p clip |
| #1519 | High frame times with a few photo layers |
| #2079 | Preview degrades in complex comps |
| #3710 | Slow preview and heavy disk-cache use |
| #2516, #2120 | Puppet lag |

**PRs:**

- **Open:** #3339 (per-frame memo of nested comps), #4180 (camera once per frame, 3 → 24 fps), #4236, #4135 (GPU ROI), #3576, #3577, #3017, #1505, #885, #856, #4235.
- **Merged:** #3336 (GPU 2.6×), #3737, #3301 (one RAM budget), #3355, #2988.

## 3. How After Effects does it (summary)

Each point below links its source.

- **Order inside a layer:** masks → effects → transform → layer styles. Layers render bottom to top. Source: [Adobe help](https://helpx.adobe.com/after-effects/using/precomposing-nesting-pre-rendering.html).
- **A non-collapsed precomp** is flattened and cropped to a 2D image.
- **Collapse Transformations** splices the nested layers into the parent and concatenates their 3×3 transforms. This applies when the precomp layer has no pixel operation and its blend mode is associative. Source: [US 6,084,597, Herbstman/Simons/Wilk, Adobe, 1996](https://patents.google.com/patent/US6084597).
- **Effects are pull-based.** PreRender declares the rects and times an effect needs, and SmartRender reads only those. Source: [SmartFX](https://ae-plugins.docsforadobe.dev/smartfx/smartfx/).
- **Caches:** RAM, disk and a persistent disk cache, reused across the timeline and across projects. Layers and precomps are cached only when they are expensive enough to be worth it. Source: [AE manual pp. 662–664](https://www.manualsdir.com/manuals/753844/adobe-after-effects.html?page=663).
- **Multi-Frame Rendering** renders whole frames on separate threads. Effects opt in to threaded rendering. A hashed Compute Cache stores intermediate results. Sources: [MFR SDK](https://ae-plugins.docsforadobe.dev/effect-details/multi-frame-rendering-in-ae/), [Compute Cache](https://ae-plugins.docsforadobe.dev/effect-details/compute-cache-api/).
- **Speculative Preview** renders comps and their precomps while the app is idle. Source: [Adobe blog, July 2021](https://blog.adobe.com/en/publish/2021/07/20/a-faster-after-effects-is-now-available-for-testing-new-multi-frame-rendering-features-in-public-beta).

## 4. Papers and patents 

The most relevant sources found by the deep research:

| Source | What it gives EffectCraft |
|---|---|
| Mullapudi et al., *Automatically Scheduling Halide Image Processing Pipelines*, SIGGRAPH 2016 ([project](http://graphics.cs.cmu.edu/projects/halidesched)) | Computes the input regions each stage needs, and tiles and fuses stages instead of materialising every intermediate. |
| Adams et al., *Learning to Optimize Halide with Tree Search and Random Programs*, SIGGRAPH 2019, with Adobe Research's M. Gharbi as co-author ([PDF](https://halide-lang.org/papers/halide_autoscheduler_2019.pdf)) | Decides jointly whether to fuse, store or recompute each intermediate. Schedules average almost 2× faster than the 2016 scheduler, without autotuning. |
| Anderson et al., *Efficient Automatic Scheduling of Imaging and Vision Pipelines for the GPU*, OOPSLA 2021, DOI 10.1145/3485486 ([arXiv](https://arxiv.org/abs/2012.07145)) | GPU scheduling with structural hashing and memoised analysis. Generated programs average 1.7× faster than earlier automatic schedulers. |
| Hou, *Efficient Incremental Computation for Halide*, 2024 proposal ([PDF](https://tylerhou.com/eicfh/eicfh.pdf)) | Keeps selected intermediates and recomputes only dirty regions; its planned evaluation includes a compositor. This is a proposal, not measured. |
| Shantzis, *A Model for Efficient and Flexible Image Computing*, SIGGRAPH 1994 ([ACM](https://history.siggraph.org/?p=119690)) | Demand-driven region-of-interest evaluation of an image graph. |
| Adobe patent US 6,084,597 (1996) ([link](https://patents.google.com/patent/US6084597)) | The Collapse Transformations mechanism for nested comps. |
| Adobe patent US 9,235,873 B2, Dow, *Tile-based caching for rendering complex artwork* (2016) ([link](https://patents.google.com/patent/US20150062182A1/en)) | Reuses partly rendered tiles from nearby zoom levels, so the viewer shows something while the full render finishes. The patent's example is Adobe Reader, not AE. |
| Adobe patent US 9,077,970 B2, Uro et al., *Independent layered content for hardware-accelerated media playback* (2015) ([PDF](https://image-ppubs.uspto.gov/dirsearch-public/print/downloadPdf/9077970)) | Layers updated independently and kept resident on the GPU. Not AE-specific. |
| McGuire et al., *A Reconstruction Filter for Plausible Motion Blur*, I3D 2012, DOI 10.1145/2159616.2159639 ([PDF](https://casual-effects.com/research/McGuire2012Blur/McGuire12Blur.pdf)) | Motion blur from colour and velocity in one pass, about 3 ms at 720p on a 2010 GPU. Its known limitation is occluded detail it can't reconstruct. |
| Guertin, McGuire, Nowrouzezahrai, *A Fast and Stable Feature-Aware Motion Blur Filter*, NVIDIA 2013 ([PDF](https://research.nvidia.com/sites/default/files/pubs/2013-11_A-Fast-and/Guertin2013MotionBlur-small.pdf)) | A more stable version of the same reconstruction approach. |
| Haeberli & Akeley, *The Accumulation Buffer*, SIGGRAPH 1990 ([MSR](https://www.microsoft.com/en-us/research/publication/the-accumulation-buffer-hardware-support-for-high-quality-rendering/)) | The multi-sample motion-blur and depth-of-field method EffectCraft uses today. |
| Porter & Duff 1984; Blinn 1994; Wallace 1981 | Premultiplied "over" is associative, which is what makes collapsing or caching a precomp give the same result. |
| Einziger, Friedman, Manes, *TinyLFU*, DOI 10.1145/3149371 ([arXiv](https://arxiv.org/abs/1512.00727)) | A cache admission policy for a bounded result cache. |
| *Checkmate* (MLSys 2020) ([PDF](https://proceedings.mlsys.org/paper_files/paper/2020/file/0b816ae8f06f8dd3543dc3d9ef196cab-Paper.pdf)) | Choosing what to store and what to recompute within a fixed memory budget. From an adjacent field (machine learning). |
| *Performance Evaluation of Image Convolution with WebAssembly* ([PDF](https://fukushima.web.nitech.ac.jp/paper/2023_iwait_oishi.pdf)); *Understanding the Performance of WebAssembly Applications*, IMC 2021 ([PDF](https://weihang-wang.github.io/papers/imc21.pdf)) | Image-kernel performance in WebAssembly. No numeric claim was verified. |
| Foundry, *NDK 2D Architecture* ([docs](https://learn.foundry.com/nuke/developers/17.0/ndkdevguide/2d/architecture.html)); Natron, *Rendering, Threading and Caching* ([docs](https://natron.readthedocs.io/en/rb-2.6/maintainers/rendering.html)); OpenImageIO *ImageCache* ([docs](https://openimageio.readthedocs.io/en/latest/imagecache.html)) | Engine design references: request-region and region-of-definition handling as part of the effect API, and source-image caching. |

**What was not found:** any published paper on AE's internal precomp cache key, its eviction policy, its buffer allocator, or how MFR admits frames against memory.

## 5. Concrete examples from other engines (verified through the GitHub API)

### Content-hash caching and precomp reuse

- **Olive:** a node hash plus input hashes at time t identify each frame, and identical hashes share one render. Commits [b563b9e](https://github.com/olive-editor/olive/commit/b563b9e783dae6550afed6844fd79f5890ff6352), [6d16ac9](https://github.com/olive-editor/olive/commit/6d16ac9f50faf6b6123d8060a9959efc0d042de9) and [ea42ca3](https://github.com/olive-editor/olive/commit/ea42ca36f5f8eb276198afc1274e23922c7c1ef7); file [framehashcache.cpp](https://github.com/olive-editor/olive/blob/master/app/render/framehashcache.cpp).
- **Graphite (Rust):** [`memo.rs`](https://github.com/GraphiteEditor/Graphite/blob/master/node-graph/nodes/gcore/src/memo.rs) returns the previous output when the context hash hasn't changed.
- **Natron:**
  - [#1834](https://github.com/NatronGitHub/Natron/pull/1834) caches region-of-definition results per request, so a node reached by n paths was no longer evaluated 2^n times; load went from **90 min to about 3 min**. This is relevant to Puppet inside nested precomps.
  - [#1242](https://github.com/NatronGitHub/Natron/pull/1242) documents its rule to cache a node's output when it has several consumers.
- **Skia/Skottie:** caches layer matrices by layer index, [4a49068](https://github.com/google/skia/commit/4a49068fafa8ea0dc25a6ede547f662152b30359).

### Buffer pooling and fewer allocations

- **Blender:**
  - Pixel storage pool: 4K playback went from **6.0 to 7.9 fps and 7.9 to 11.5 fps** on Windows, and **5.6 to 9.5 fps** on Linux. [017b6f9](https://github.com/blender/blender/commit/017b6f9d6cf2b72a81c63895758566c79bbad7b0).
  - GPU compositor texture pool: [89e0472](https://github.com/blender/blender/commit/89e0472e49358b2ab313e7cad92be347e726b5e6).
  - Copy-on-write image buffers: [3bd35d9](https://github.com/blender/blender/commit/3bd35d9a4b22493519079d808bf70eecaf523fdc).
- **MLT** [#1355](https://github.com/mltframework/mlt/pull/1355) removed RGBA round-trips and a second deep copy per frame. A real 4K project went from **8.5 to 34.3 fps**. Its pool code is [`mlt_pool.c`](https://github.com/mltframework/mlt/blob/master/src/framework/mlt_pool.c).
- **FFmpeg:** a frame pool per filter link, [0c59d40](https://github.com/FFmpeg/FFmpeg/commit/0c59d40ae06b680de366663d77b4124947813367) and [`framepool.c`](https://github.com/FFmpeg/FFmpeg/blob/master/libavfilter/framepool.c).
- **Vello:**
  - [#2038](https://github.com/linebender/vello/pull/2038) shares gradient tables through an `Arc`; 64k fills went from **1,046 MiB to 40 MiB**.
  - [#1915](https://github.com/linebender/vello/pull/1915) reuses a staging belt for uploads.
  - [#2078](https://github.com/linebender/vello/pull/2078) adds a way to free scene and renderer memory.
- **OpenImageIO:** keeps half-float and 16-bit data in its native format in the cache, **halving the cache size** for 16-bit images. [19bd0fd](https://github.com/AcademySoftwareFoundation/OpenImageIO/commit/19bd0fd56978e9f0176785862e24f1829353978e).
- **Graphite:**
  - [#4855](https://github.com/GraphiteEditor/Graphite/pull/4855) uploads each image to the GPU once and frees textures that are no longer used.
  - [#4446](https://github.com/GraphiteEditor/Graphite/pull/4446) keeps IDs stable across frames so atlas slots get reused.

### Cache budgets and eviction

- **Natron:** an LRU hash table with a byte budget that spills to disk. See [`Cache.h`](https://github.com/NatronGitHub/Natron/blob/RB-2.6/Engine/Cache.h), [#1390](https://github.com/NatronGitHub/Natron/pull/1390) and [#1389](https://github.com/NatronGitHub/Natron/pull/1389).
- **Blender VSE:** the cache rewrite moved to a budget that covers only the cache, [9e4c265](https://github.com/blender/blender/commit/9e4c26574a63ce526eddce57c2c10b4ef5ce8f3d). The compositor playback cache is [0f5669b](https://github.com/blender/blender/commit/0f5669bbfb1891e08790ef8e0c8a83d4c789fbb1).
- **Friction:** a memory handler driven by system memory pressure, [`memoryhandler.cpp`](https://github.com/friction2d/friction/blob/main/src/app/memoryhandler.cpp).
- **Graphite:** a GPU texture cache with LRU eviction, [`texture_cache.rs`](https://github.com/GraphiteEditor/Graphite/blob/master/node-graph/libraries/wgpu-executor/src/texture_cache.rs).

### Region of interest, tiles, and the plug-in contract

- **OpenFX:** regions of interest, tiles and render scale are part of the host–plug-in API. See [`ofxImageEffect.h`](https://github.com/AcademySoftwareFoundation/openfx/blob/main/include/ofxImageEffect.h) (#L204 regions of interest, #L1035 tiles, #L1404 render scale). This is the model for the WASM ABI.
- **Natron:** pull-based rendering of the visible region at the current zoom, [`EffectInstance.cpp`](https://github.com/NatronGitHub/Natron/blob/RB-2.6/Engine/EffectInstance.cpp).
- **Rendering in bands to bound memory:** rlottie [#512](https://github.com/Samsung/rlottie/pull/512) and Vello [#1795](https://github.com/linebender/vello/pull/1795).

### Parallelism

- **Skottie:** multi-frame export with a separate animation instance per thread, [c245673](https://github.com/google/skia/commit/c24567340234c03b84330cc607128741abd957cb).
- **MLT slices:** [`mlt_slices.c`](https://github.com/mltframework/mlt/blob/master/src/framework/mlt_slices.c). [#1374](https://github.com/mltframework/mlt/pull/1374) made brightness **4.7–8.1× faster** with bit-identical output, and [#1381](https://github.com/mltframework/mlt/pull/1381) added further bit-exact speedups.
- **FFmpeg:** slice threading for filters, [129bb23](https://github.com/FFmpeg/FFmpeg/commit/129bb238430ec45a3b5f8f1d384df590ddf7b62f).
- **Graphite:** row-parallel raster nodes, [#4859](https://github.com/GraphiteEditor/Graphite/pull/4859).

### GPU scheduling

- **Blender:**
  - Removing a GPU sync after every operation made complex trees **over 10× faster**, [f817949](https://github.com/blender/blender/commit/f8179495b523b8964f33ee53d5a3fcca2c4471b8).
  - Letting the GPU pipeline scheduled frames raised 4K EXR playback from **6.5 to 19 fps**, [431235e](https://github.com/blender/blender/commit/431235eb02ca8a24093678bc4f2d6837b0bdfbcd).
- **Graphite:** a frame budget for re-evaluation, [#4758](https://github.com/GraphiteEditor/Graphite/pull/4758).

### Effect algorithms

- **Blender fast Gaussian blur:** downsample, blur at low resolution, then upsample. **10× faster on CPU and 2–4× on GPU**, [a778dee](https://github.com/blender/blender/commit/a778deeca6cf59d66fcf8bf96cc5cb32640f20c7).
- **Blender motion blur from velocity vectors** instead of rendering time samples, [b229d32](https://github.com/blender/blender/commit/b229d320864d56cd45f39ad39745e028a01fb3e0).
- **Skottie Fractal Noise:** values that don't change per pixel are computed before the shader runs, about 20% faster, [decc9ae](https://github.com/google/skia/commit/decc9ae2fc9bd4cc40fe1a52ecf2b1e199c00f24).

## 6. What the findings point to

This mapping is the synthesis of sections 2–5. The order follows the deep-research report: measure first, then cache what repeats and fix memory ownership, then parallelise.

| Priority | Change | Fixes | Evidence |
|---|---|---|---|
| P0 | Instrument live bytes, allocations, cache misses, nested-comp evaluations and CPU↔GPU transfer bytes per frame (ties into #2871) | Unexplained memory growth and the 3-hour estimate | deep-research report |
| P0 | Cache or memoise precomp results by content identity, and merge identical requests already in flight (#2275 / PR #3339) | Precomps rendered once per use and once per motion-blur sample; Puppet in nested precomps | AE caches nested comps; Olive, Graphite `memo.rs`, Natron #1834; US 6,084,597 |
| P0 | Pool CPU buffers and cap how many frames export admits by a byte budget, instead of an uncapped `par_iter` | Allocation churn on every frame; #4298 RAM growth | Blender 017b6f9; FFmpeg and MLT pools; MLT #1355 |
| P1 | Keep a dependency key per node that updates when the node changes, instead of `format!("{:?}")` every frame | Key-building cost; weak reuse | Olive hash cache; Halide 2021 structural hashing |
| P1 | Pass regions of interest and regions of definition through effects and the WASM ABI (OpenFX model), with cropped intermediates | Full-comp work for small layers and effects | Shantzis 1994; Nuke NDK; OpenFX; AE SmartFX rects; PR #4135 |
| P1 | Keep GPU chains on the GPU and count every readback | GPU slower than CPU (#3731) | Blender f817949; Adobe US 9,077,970 |
| P2 | Build resources that don't change across motion-blur samples (geometry, textures, shadow maps, unchanged precomps) once per frame in Advanced 3D | Scene rebuilt per sample | deep-research report; PR #4180 (3 → 24 fps) |
| P2 | Store f16 or 8-bit where tests show no visible change, and keep f32 for maths that needs it | 16 B/px everywhere | OpenImageIO 19bd0fd; deep-research report |
| P2 | Fewer copies in the WASM ABI, then benchmark a JIT runtime and tiles across cores (#3206) | Plug-in lag | OpenFX tiles; WASM papers |
| P3 | Optional velocity-based motion-blur preview, clearly labelled, with the accurate path kept for final render | Remaining preview lag | McGuire 2012; Guertin 2013; Blender b229d32 |

No speedup figure for EffectCraft is claimed here. Every number above was measured in the cited project, not in EffectCraft.


## Comment by matthewdonsemail-lab 2026-11-30T17:26:31Z
# Render speed and memory, round 2 (part 1 of 2): spec for the caching layer, memory bounds and low-level changes

Round 2 of the research in this issue, compiled 2026-11-30 to 2026-12-01. Research only: no code was changed.

- **Engine version:** `storytold/effectcraft` main @ `3e98b237` (v0.26.0). Every EffectCraft link points to main; line numbers are as of that commit.
- **Competitors read:** powermove @ [`2ae19e7`](https://github.com/iterative-computer/powermove/commit/2ae19e76ccd010098d43e39163c38b3c2d6ddaf4) and Lumit @ [`634cbce`](https://github.com/luminalmvm/Lumit/commit/634cbceddbff4f6c0568f02f3dfeac762cab85fc), source only, nothing built or run. Their links point to `main`; swap in the commit to pin them.
- **Numbers:** every figure below was measured in the cited project or paper, by its authors. None is a prediction for EffectCraft.
- **Papers:** confirmed from abstract or metadata pages; quoted results come from abstracts unless marked.

## 0. Summary

1. **The cache has no identity for the things that repeat.** Precomps and movie footage get no key at all ([`cache.rs L887-L1019`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L887-L1019), `None` at L899 and L927), and every other key is built by `Debug`-formatting the property tree per layer per frame ([`cache.rs L639-L664`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L639-L664)). Lumit keys frames, effect outputs and precomps by a 128-bit hash of evaluated values ([`lib.rs L1-L21`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-eval/src/lib.rs#L1-L21)) and renders a precomp once however often it is used ([`realise.rs L731-L777`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/realise.rs#L731-L777)).
2. **Memory is unbounded in the places users crash.** When no render cap applies, export collects an uncapped `into_par_iter` ([`pipeline.rs L205-L235`](https://github.com/storytold/effectcraft/blob/main/crates/export/src/pipeline.rs#L205-L235)), and four long-lived stores sit outside the memory accountant (section 2.2). Lumit's cap of 2 frames in flight took a peak working set from 17.4 GB to 1.0 GB ([Lumit PR #748](https://github.com/luminalmvm/Lumit/pull/748)).
3. **Buffers are the wrong size and never reused.** Everything is f32 RGBA at 16 B/px with no pool ([`lib.rs L27`](https://github.com/storytold/effectcraft/blob/main/crates/raster/src/lib.rs#L27)). Both competitors composite in f16 on the GPU and pool their targets; powermove's circulating export buffers cut heap from 4.32 GB to 0.44 GB over 120 frames ([`perfbench.md L416`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L416)).
4. **An edit does not stop the work it made stale.** Running renders are not interrupted ([`frames.rs L1675-L1701`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L1675-L1701)), and adaptive resolution re-keys every layer ([`cache.rs L934`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L934)). Lumit cancels by epoch ([`epoch.rs L1-L11`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-eval/src/epoch.rs#L1-L11)); powermove keeps one full-size surface valid under zoom and pan ([`policy.rs L127-L143`](https://github.com/iterative-computer/powermove/blob/main/apps/native/crates/engine-service/src/policy.rs#L127-L143)).
5. **The plug-in runtime is an interpreter.** EffectCraft pins wasmi 2.0.0 ([`Cargo.toml L88`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L88)). On the Stitch project's CoreMark table, Wasmtime scores 12807 against Wasmi's 788 on Mac ([Stitch README](https://github.com/makepad/stitch/blob/HEAD/README.md)). Neither competitor runs WASM plug-ins at all; both run third-party effects as GPU shaders.

## 1. Scope

Round 2 looked at what round 1 left open:

- **Engine:** what invalidates each cache, how the RAM-preview lanes are fed, which buffers outlive a frame, the edit-to-pixel path, video decode, and the rendering dependencies with versions.
- **Users:** 17 further searches of the ArtCraft Discord `#effectcraft` channel (cache, export, RAM, crash, freeze, GPU, preview, playback, precomp, 3D, motion blur, plugin, wasm, version, plus server-wide "render slow" and "memory leak"), read-only, paraphrased here without names.
- **Competitors:** powermove and Lumit, from source.
- **Other projects:** ones round 1 did not cover (section 4).
- **Papers:** the caching layer, low-level optimisation, avoiding re-renders, memory bounds, interactive latency, and WASM runtimes.
- **Public discussion:** X, Reddit, Hacker News, YouTube and TikTok searched through treg.
- **Deep research:** one Parallel run (pro-fast) on the papers and prior art behind each change. Its additions are in section 7.

## 2. Problems

### 2.1 User reports mapped to issues and code

| Report (Discord, Oct–Nov 2026, paraphrased) | Tracked in | Code path it points to |
|---|---|---|
| A 20-second comp estimated at 3 hours. A 24-second 4K60 clip took 20 minutes; the same clip took 92 seconds in Resolve. A 7-minute video took 20 minutes with the GPU idle. | [#2240](https://github.com/storytold/effectcraft/issues/2240), [#3706](https://github.com/storytold/effectcraft/issues/3706), [#2392](https://github.com/storytold/effectcraft/issues/2392) | Per-frame precomp re-render ([`pipeline.rs L968-L1013`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L968-L1013)); per-frame allocation ([`pipeline.rs L707`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L707)); key building ([`cache.rs L887-L1019`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L887-L1019)) |
| RAM went from 7 GB to 34 GB while editing a 30-second comp. "A memory leak relating to rendering caches where it spikes up over time." | [#4298](https://github.com/storytold/effectcraft/issues/4298), [#1215](https://github.com/storytold/effectcraft/issues/1215), [#2421](https://github.com/storytold/effectcraft/issues/2421) | Stores outside the accountant (section 2.2); the accountant is off until a session applies a budget ([`memory.rs L250-L253`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/memory.rs#L250-L253)) |
| Export crashed at 21 seconds. A maintainer read the log: the GPU rendered one frame at a time and fit in 4 GB; the engine then measured software as faster, switched, and rendered 16 frames at once, one per CPU thread, at about 1.4 GB each. | [#897](https://github.com/storytold/effectcraft/issues/897), [#4298](https://github.com/storytold/effectcraft/issues/4298) | Uncapped `into_par_iter().collect()` ([`pipeline.rs L205-L235`](https://github.com/storytold/effectcraft/blob/main/crates/export/src/pipeline.rs#L205-L235)) |
| Render crashes every time, even at quarter resolution with 10 GB of cache allocated. Clearing caches and changing versions did not help. | [#1215](https://github.com/storytold/effectcraft/issues/1215), [#4079](https://github.com/storytold/effectcraft/issues/4079) | Same as the two rows above; GPU memory growth over a long queue run |
| "Caching doesn't work in anything with more than about 4 layers", on 128 GB of RAM. Playback stalls at "caching frames" on an RTX 4090. Preview stops playing. | [#4171](https://github.com/storytold/effectcraft/issues/4171), [#3710](https://github.com/storytold/effectcraft/issues/3710), [#2079](https://github.com/storytold/effectcraft/issues/2079) | Lanes of 4 threads and frames stored uncompressed ([`frames.rs L813-L848`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L813-L848), [`frames.rs L151-L171`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L151-L171)); every layer re-keyed per frame |
| Slower after an update; one user went back to a month-old build. | [#4171](https://github.com/storytold/effectcraft/issues/4171) | Not located. A regression check on work counters would find it (S0) |
| A text layer at 2000% scale rendered a 12k image even when off screen. | PR [#4135](https://github.com/storytold/effectcraft/issues/4135) | No region of interest in the layer key or CPU path ([`cache.rs L955-L961`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L955-L961)) |
| Roto Brush re-renders the whole clip after one stroke. | none found | Roto cache is a 768 MiB FIFO outside the accountant ([`roto.rs L258-L291`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/roto.rs#L258-L291)); invalidation granularity not read |
| Inactive comp tabs keep caching. | [#4185](https://github.com/storytold/effectcraft/issues/4185) | A tab switch does not drop the old comp's queued jobs ([`frames.rs L1669-L1689`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L1669-L1689)), inference |
| Export sat at 0% and Stop did nothing, though the preview was fully cached. | none found | Export uses its own two caches, not the preview frames ([`pipeline.rs L386-L391`](https://github.com/storytold/effectcraft/blob/main/crates/export/src/pipeline.rs#L386-L391)); running renders are not cancelled |
| Footage preview lags; long-GOP MP4 is "an instant lag machine". | [#3710](https://github.com/storytold/effectcraft/issues/3710) | Backward or out-of-window seeks restart from the keyframe ([`craft_source.rs L1994-L2026`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/craft_source.rs#L1994-L2026)) |
| Third-party glow plug-in makes export "take ages"; its author says it has no GPU path. | [#3206](https://github.com/storytold/effectcraft/issues/3206) | wasmi interpreter with five or more full-frame copies per call ([`wasm.rs L164-L201`](https://github.com/storytold/effectcraft/blob/main/crates/plugin/src/wasm.rs#L164-L201)) |
| GPU usage at 5%; the GPU setting falls back to "No GPU: software". | [#3731](https://github.com/storytold/effectcraft/issues/3731), [#3706](https://github.com/storytold/effectcraft/issues/3706) | A CPU step forces readback and re-upload ([`walk.rs L68-L74`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L68-L74)); the desktop reads GPU frames back for display ([`frames.rs L513-L520`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L513-L520)) |
| Enabling a 3D layer causes heavy lag. | [#4179](https://github.com/storytold/effectcraft/issues/4179), PR [#4180](https://github.com/storytold/effectcraft/issues/4180) | Scene and shadow maps rebuilt per motion-blur sample ([`scene.rs L1080-L1167`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv/scene.rs#L1080-L1167)) |
| FilmCraft: a 1-hour 1080p video took 3 hours. | not in this repo | Not read; FilmCraft is a separate codebase |

One fix already landed: PR [#2795](https://github.com/storytold/effectcraft/issues/2795) keeps preview frames an edit cannot reach, using `Project::dirty_spans` ([`dirty.rs L21-L78`](https://github.com/storytold/effectcraft/blob/main/crates/project/src/dirty.rs#L21-L78)).

**Public discussion (treg).** Outside Discord there is almost none on EffectCraft's speed. X posts are showcases and repo lists ([example](https://x.com/i/web/status/2114723493149335841)), r/ArtCraftAI posts are about plug-ins ([example](https://www.reddit.com/r/ArtCraftAI/comments/1xc5ula/)), Hacker News has no EffectCraft story, and YouTube and TikTok returned nothing on the topic. Powermove's launch post claims "6x less memory than After Effects" ([X, 2026-11-28](https://x.com/imjudekim/status/2126574561579970727)); its README gives 660 MB against 4.10 GB and scrub at 65 against 18 fps, with no method in the repo ([`README.md L37`](https://github.com/iterative-computer/powermove/blob/main/README.md#L37)). Lumit's posts make no speed claims ([example](https://x.com/i/web/status/2123032485881659422)).

### 2.2 What round 2 found in the engine

**Cache identity and invalidation**

- **No revision or dirty region anywhere in a pixel-cache key.** An edit clones the project, swaps the `Arc` and bumps a revision; it touches no cache ([`edit.rs L32-L105`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/session/edit.rs#L32-L105)).
- **The layer key** is a hand-written FNV-1a 64-bit loop fed mostly through `format!("{:?}")`. It covers scale, draft, bit depth and comp size, and omits the ROI and the Transform group ([`cache.rs L887-L1019`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L887-L1019)).
- **Layer-valued effect parameters** fold the referenced layer into the key, and for a referenced precomp every child layer recursively ([`dependencies.rs L129-L201`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache/dependencies.rs#L129-L201)).
- **Two renders of the same key do not wait for each other.** The second render's work is thrown away ([`cache.rs L280-L300`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L280-L300)).
- **One changed footage file clears the whole layer cache** ([`footage_reload.rs L340-L348`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/footage/footage_reload.rs#L340-L348)).
- **The preview frame key** identifies comps by `Arc` address, so the cache keeps up to 64 project snapshots alive ([`frames.rs L1154-L1189`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L1154-L1189)). With one expression anywhere in the reached comps, every item in the project counts toward the key ([`frames.rs L556-L625`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L556-L625)).

**Stores outside the memory accountant**

The accountant ([`memory.rs L163-L181`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/memory.rs#L163-L181)) holds the layer caches, footage pool, EXR planes, preview frames and disk write queue. It does not hold:

| Store | Bound | Where |
|---|---|---|
| Per-movie decoded GOP cache | 384 MiB per open source, up to 256 sources | [`craft_source.rs L60-L64`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/craft_source.rs#L60-L64), [`pool.rs L520-L531`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/pool.rs#L520-L531) |
| WASM plug-in instances | up to 1 GiB each, pool with no cap and no trim | [`wasm.rs L149-L161`](https://github.com/storytold/effectcraft/blob/main/crates/plugin/src/wasm.rs#L149-L161) |
| Animated GIF and WebP | 1 GiB per file, never evicted | [`gif_anim.rs L17-L29`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/gif_anim.rs#L17-L29) |
| Expression `sampleImage` cache | 32 f32 layer images per thread | [`sample.rs L29-L39`](https://github.com/storytold/effectcraft/blob/main/crates/expr/src/sample.rs#L29-L39) |
| Roto segmentations | 768 MiB | [`roto.rs L258-L291`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/roto.rs#L258-L291) |
| All GPU pools | 256 MiB texture free list, 256 MiB readback staging, 192 MiB upload staging | [`context.rs L113-L134`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/context.rs#L113-L134), [`upload.rs L14-L60`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/upload.rs#L14-L60) |

The code's own comment says 384 MB per open movie ran the browser out of memory ([`queries.rs L165-L169`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/settings/prefs/queries.rs#L165-L169)).

**Lanes and latency**

- **Threads:** `available_parallelism` clamped to 2–16, in lanes of 4, plus an equal pool for the viewer frame and a separate decode pool of 4–32 ([`frames.rs L813-L880`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L813-L880), [`pool.rs L492-L507`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/pool.rs#L492-L507)).
- **Cancellation:** a newer revision drops queued jobs only. The cancel flag is read by footage decodes and after the render returns ([`frames.rs L2304-L2308`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L2304-L2308)).
- **No low-resolution-first path.** One whole frame is rendered; the previous revision shows meanwhile ([`frames.rs L1115-L1149`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L1115-L1149)).
- **Adaptive resolution** halves the scale while dragging ([`viewer_frames.rs L108-L112`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/app/viewer_frames.rs#L108-L112)), and scale is in every layer key.
- **Each edit copies the edited comp.** The docs measure 8–20 ms for one property in a 5,000-layer comp and list structural sharing as "left for later" ([`architecture.md L817-L851`](https://github.com/storytold/effectcraft/blob/main/docs/architecture.md#L817-L851)).

**Decode**

- Pure-Rust codecs, no FFmpeg, no hardware decode; hardware decode is listed as a gap ([`gaps.md L74`](https://github.com/storytold/effectcraft/blob/main/docs/gaps.md#L74)).
- One mutex-guarded decoder per file ([`craft_source.rs L1865`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/craft_source.rs#L1865)).
- Sequential read-ahead starts a new OS thread per frame ([`pool.rs L1655-L1676`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/pool.rs#L1655-L1676)).
- Float and 8-bit versions of one frame are separate entries, so a movie shown both plain and masked is decoded twice ([`pipeline.rs L1106-L1108`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L1106-L1108)).

**Build**

`lto = "thin"`, `codegen-units = 1`, no `target-cpu` flag, no SIMD crate, no `#[global_allocator]`, and `unsafe_code = "forbid"` ([`Cargo.toml L157-L238`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L157-L238)).

## 3. Other projects: powermove and Lumit

### 3.1 Lumit (Rust, Flutter UI, wgpu 24, GPL-3.0, Windows/macOS/Linux)

- **Keys are content hashes of evaluated values.** A frame key is a 128-bit truncated blake3 over comp size, quality, each visible layer's evaluated property values at that time, effect parameters, masks, camera and footage identity. No ids and no timeline position ([`lib.rs L323-L345`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-eval/src/lib.rs#L323-L345)). An algorithm version is fed into every key.
- **There is no invalidation step.** An edit changes values, values change hashes, and old entries age out. Undo is warm at once, and a rename costs nothing ([`framecache.rs L16-L41`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-bridge/src/framecache.rs#L16-L41)). Before this, with positional keys, every commit emptied the cache ([Lumit PR #20](https://github.com/luminalmvm/Lumit/pull/20)).
- **Key cost is budgeted:** at most 1 ms on a 2,000-clip comp, CI baseline 0.047 ms ([`13-PERFORMANCE-RULES.md L52`](https://github.com/luminalmvm/Lumit/blob/main/docs/13-PERFORMANCE-RULES.md#L52), [windows.json](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-bench/baselines/windows.json)).
- **A precomp has its own key** from a fresh hasher, and the parent folds it in ([`lib.rs L273-L279`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-eval/src/lib.rs#L273-L279)). Layer, matte and effect-input uses all go through one function, so five uses render once ([`realise.rs L731-L777`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/realise.rs#L731-L777)).
- **Every effect's output is cached** under a chained name of the source and each op up to it, so editing the last effect re-runs only that effect ([`fxops.rs L253-L272`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/fxops.rs#L253-L272)).
- **Only committed renders add entries.** Drag previews and playback read the effect cache but never fill it ([`fxops.rs L266-L271`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/fxops.rs#L266-L271)).
- **Eviction is cost-aware:** staleness × bytes ÷ recompute cost, with the displayed frame and a window round the playhead pinned ([`lib.rs L37-L58`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-cache/src/lib.rs#L37-L58)).
- **Three tiers.** A frame evicted from VRAM is read back asynchronously, lands in RAM, then is written behind to disk as LZ4 ([`headless.rs L176-L189`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/headless.rs#L176-L189), [`disk.rs L1-L18`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-cache/src/disk.rs#L1-L18)).
- **f16 working format**, one command buffer per frame, and the viewer gets a shared GPU handle with no readback ([`lib.rs L1709`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-gpu/src/lib.rs#L1709), [`headless.rs L410-L420`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/headless.rs#L410-L420)).
- **Back-pressure:** 2 frames, 2 precomp batches and 4 GPU submissions in flight ([`pacing.rs L9-L21`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-gpu/src/pacing.rs#L9-L21)).
- **One budget ledger** that every frame-sized allocation reserves against; a refusal triggers a fixed degradation ladder ([`lib.rs L1-L45`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-budget/src/lib.rs#L1-L45), [`13-PERFORMANCE-RULES.md L101-L128`](https://github.com/luminalmvm/Lumit/blob/main/docs/13-PERFORMANCE-RULES.md#L101-L128)).
- **Epoch cancellation,** checked at node and tile boundaries about every 10 ms of work ([`05-ARCHITECTURE.md L37-L40`](https://github.com/luminalmvm/Lumit/blob/main/docs/05-ARCHITECTURE.md#L37-L40)).
- **Motion blur** re-evaluates only the transform per sample and draws the same texture ([`composite.rs L196-L201`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-gpu/src/composite.rs#L196-L201)). Whole-composite accumulation keeps a running sum, so peak memory is two targets plus one sample ([`composite.rs L1225-L1240`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-gpu/src/composite.rs#L1225-L1240)).

| Lumit change | Measured by its authors | Source |
|---|---|---|
| Export pipeline rework, 4K60 single clip | about 6 → about 42 fps, output identical | [PR #320](https://github.com/luminalmvm/Lumit/pull/320) |
| Kept rasters for shapes and text | shape at 400%: 20.8 → 0.49 ms a frame; text at 250%: 8.6 → 0.51 ms | [PR #719](https://github.com/luminalmvm/Lumit/pull/719) |
| 2 frames in flight | working set 17.4 → 1.0 GB; dedicated VRAM 11.2 → 3.0 GB; crash → stable | [PR #748](https://github.com/luminalmvm/Lumit/pull/748) |
| 4 GPU submissions in flight | 8.3 → 5.0 GB and 226 → 176 s | [PR #842](https://github.com/luminalmvm/Lumit/pull/842) |
| Flush precomps that have no key | VRAM 7.0 → 2.9 GB | [PR #754](https://github.com/luminalmvm/Lumit/pull/754) |
| One memory budget | a 1 GB budget no longer reaches 10–12 GB | [PR #929](https://github.com/luminalmvm/Lumit/pull/929) |
| Expression engine built once | about 370 µs → 1.08 µs per evaluation | [PR #52](https://github.com/luminalmvm/Lumit/pull/52) |

### 3.2 powermove (Rust, wgpu 30 on Metal, AGPL-3.0, macOS Apple silicon only)

- **No general layer or precomp cache yet.** Its design doc says so ([`pm-render.md L438-L439`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/pm-render.md#L438-L439)). It has narrower caches validated by **revision counters and node identity**, not hashes.
- **Draw reuse:** a layer's planned draws are reused while the revision counters of the layer, its parents and its groups are unchanged ([`perf.md L391-L437`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perf.md#L391-L437)).
- **Frame prefix:** a GPU copy of the target after the first N unchanged draws; the next frame draws only what is above it ([`perf.md L439-L462`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perf.md#L439-L462)).
- **Comp twins:** a nested comp planned identically twice in one frame renders once ([`perfbench.md L423`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L423)).
- **Disk frame keys are per frame, by what that frame reads:** a global fingerprint plus a digest of only the layers whose span meets the frame, widened by half the shutter. Anything that could couple a frame to inputs it does not name falls back to the whole document ([`frame_inputs.rs L1-L27`](https://github.com/iterative-computer/powermove/blob/main/apps/native/crates/engine-service/src/frame_inputs.rs#L1-L27)).
- **A whole-comp surface stays valid under zoom and pan.** The display pass samples a crop of it ([`policy.rs L127-L143`](https://github.com/iterative-computer/powermove/blob/main/apps/native/crates/engine-service/src/policy.rs#L127-L143)).
- **Formats:** `rgba16float` intermediates by default, and SDR video stays `Rgba8Unorm` at the source ([`rust-engine.md L590-L601`](https://github.com/iterative-computer/powermove/blob/main/docs/rust-engine.md#L590-L601), [`pm-render.md L200-L231`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/pm-render.md#L200-L231)).
- **Target pool** keyed by size, format and usage, with targets returned as soon as the last pass reading them is recorded ([`target.rs L127-L257`](https://github.com/iterative-computer/powermove/blob/main/engine/crates/pm-gpu/src/target.rs#L127-L257)).
- **Memory governor:** each cache registers a weight and an eviction callback; the budget halves on a memory-pressure warning ([`lib.rs L1-L66`](https://github.com/iterative-computer/powermove/blob/main/engine/crates/pm-memory/src/lib.rs#L1-L66)).
- **Two-stage paused frame:** a quick preview, then after 0.3 s idle a "settle" render submitted in GPU time slices that give way to interaction ([`slices.rs L1-L30`](https://github.com/iterative-computer/powermove/blob/main/engine/crates/pm-render/src/slices.rs#L1-L30)).
- **Adaptive resolution with hysteresis:** 8 to 32 quick frames before returning to full ([`policy.rs L152-L200`](https://github.com/iterative-computer/powermove/blob/main/apps/native/crates/engine-service/src/policy.rs#L152-L200)).
- **Export** runs in a child process from a frozen snapshot, as two threads with a queue of one frame between them ([`export.md L34-L52`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/export.md#L34-L52)).
- **Where its CPU time went:** on a 500-layer comp, 85% of compose time was planning (property evaluation, matrices) and 14% encoding and GPU submission; by leaf, `memcmp` 28% and `malloc/free` 13% ([`perf.md L106-L120`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perf.md#L106-L120)).
- **Method:** it counts deterministic work (texture allocations, bytes, bind groups, heap allocations) and CI ratchets the counts ([`perfbench.md L20-L97`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L20-L97)).

| powermove change | Measured by its authors | Source |
|---|---|---|
| Export: one staging buffer and a recycled target | buffer bytes 1.99 GB → 16.9 MB; 23.3–23.8 → 15.0–15.7 ms a frame | [`perfbench.md L411`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L411) |
| Export: pixel buffers circulate | heap 4.32 → 0.44 GB over 120 frames | [`perfbench.md L416`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L416) |
| Drag one solid among 500 layers, draw reuse plus frame prefix | 5.26 → 1.75 ms with GPU | [`perf.md L498-L504`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perf.md#L498-L504) |
| Bind groups kept across frames | 98 → 4 creations a frame | [`perfbench.md L414`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L414) |
| Disk frame codec | 1080p frame 3.9 MB against 16.6 MB raw, load about 14 ms | [`engine-service.md L525-L529`](https://github.com/iterative-computer/powermove/blob/main/docs/native/engine-service.md#L525-L529) |
| V1 (Electron) export of long-GOP footage: sequential decode and overlapped stages | 10 s of footage 135.7 → 10.8–13.1 s | [PR #186](https://github.com/iterative-computer/powermove/pull/186) |

Its own bad numbers are in the repo too: under heavy load the Rust engine exported 120 frames in 50.23 s against 4.56 s for the old compositor, "not explained" ([`perfbench.md L513-L532`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L513-L532)).

## 4. New approaches from projects building in the same direction

Round 1's projects are not repeated. "No number" means the source gives none.

| Approach | Project | What it does | Measured |
|---|---|---|---|
| Hash bytes, not text | Manim | The scene-cache key serialised objects to text; the fix hashes shape, dtype and exact bytes | 811.60 → 49.06 ms hashing; it also fixed stale hits ([PR #4883](https://github.com/ManimCommunity/manim/pull/4883)) |
| Chained-hash node key | darktable | Key for node N folds every upstream module's params plus the ROI; a lookup needs hash and size to match | no number ([pixelpipe_cache.c](https://github.com/darktable-org/darktable/blob/master/src/develop/pixelpipe_cache.c)) |
| Constrained memoisation | Typst `comemo` | Records which parts of a big input a call read; reuses the result while those reads still match | no number ([README](https://github.com/typst/comemo/blob/HEAD/README.md)) |
| Memoised pure plug-in calls | Typst | WASM plug-in functions must be pure and are memoised, on wasmi | no number ([plugin.rs](https://github.com/typst/typst/blob/HEAD/crates/typst-library/src/foundations/plugin.rs)) |
| Durability | salsa, rust-analyzer | Subgraphs that only read durable inputs skip re-validation | about 300 ms of re-checking avoided per edit ([blog](https://rust-analyzer.github.io/blog/2023/07/24/durable-incrementality.html)) |
| Version-pair dirty flags | TiXL | Dirty means source and cached versions differ; a visit tick walks a diamond once | no number ([DirtyFlag.cs](https://github.com/tixl3d/tixl/blob/HEAD/Core/Operator/Slots/DirtyFlag.cs)) |
| Cache after N unchanged frames | Flutter | A layer is cached only after 3 unchanged frames, with a cap on new entries per frame | no number ([raster_cache.h](https://github.com/flutter/flutter/blob/HEAD/engine/src/flutter/flow/raster_cache.h)) |
| Dirty-region lists | ThorVG | Collects old and new bounds of changed paints and draws only inside the merged list | no number ([commit](https://github.com/thorvg/thorvg/commit/07331eb76c155c8a0eda24e2e5eb94344013665e)) |
| Self-sizing node caches | VapourSynth | Each node's cache grows on near misses and shrinks with no hits, under one limit | no number ([vscore.cpp](https://github.com/vapoursynth/vapoursynth/blob/HEAD/src/core/vscore.cpp)) |
| Budget from free RAM | Remotion | Frame cache is half of free RAM, clamped 240 MB to 20 GB, with an emergency check under 100 MB | no number ([max_cache_size.rs](https://github.com/remotion-dev/remotion/blob/HEAD/packages/compositor/rust/max_cache_size.rs)) |
| Demand-driven regions | libvips | A threadpool pulls regions through the chain; only regions in flight exist | 0.57 s and 94 MB peak against ImageMagick 4.41 s and 1500 MB ([wiki](https://github.com/libvips/libvips/wiki/Speed-and-memory-use)) |
| Periodic GPU submit | Ruffle | Many cached bitmaps in one frame ran wgpu out of memory; the fix submits inside the loop | crash fixed ([commit](https://github.com/ruffle-rs/ruffle/commit/164a092a304f9f0ffe245b5c37e14dcecf607a3c)) |
| Native texture import | Gyroflow | Wraps the decoder's D3D11, Vulkan, CUDA or Metal texture as a wgpu texture | no number ([wgpu_interop.rs](https://github.com/gyroflow/gyroflow/blob/HEAD/src/core/gpu/wgpu_interop.rs)) |
| Async pooled readback | Bevy | Readback is copied to a pooled buffer and mapped asynchronously | no number ([PR #15419](https://github.com/bevyengine/bevy/pull/15419)) |
| Fill ahead only | libopenshot | The cache thread stopped requesting frames behind the playhead, which forced backward seeks | no number ([PR #179](https://github.com/OpenShot/libopenshot/pull/179)) |
| Allocator swap | uv, sway, nushell | jemalloc or mimalloc as global allocator | uv 1.149 s → 552.6 ms ([PR #10269](https://github.com/astral-sh/uv/pull/10269)); nushell startup 17–22% ([PR #9415](https://github.com/nushell/nushell/pull/9415)) |
| Register-machine interpreter | wasmi 0.32 | Register bytecode and lazy translation | CoreMark 657 → 1457 on EPYC 7763 ([blog](https://wasmi-labs.github.io/blog/posts/wasmi-v0.32/)) |

*Continued in the next comment (part 2 of 2): the spec, dependencies, Parallel additions and what was not found.*


## Comment by matthewdonsemail-lab 2026-11-30T17:26:38Z
# Render speed and memory, round 2 (part 2 of 2)

## 5. The spec

Each change lists the practice, the EffectCraft files, the dependencies, the backing, and how to measure it. Order follows dependency: S0 first, then S1, because S2–S4 need its keys.

### S0. Count work before changing it

- **Practice:** deterministic per-frame counters: bytes allocated, buffers allocated, layer-cache hits and misses, key-build time, nested-comp evaluations, CPU↔GPU bytes, live bytes per holder. Fail CI when a count rises.
- **Files:** the accountant ([`memory.rs L163-L181`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/memory.rs#L163-L181)) already knows live bytes per registered holder. `cargo xtask bench` exists and gap G5 asks for tracked numbers ([`gaps.md L278-L287`](https://github.com/storytold/effectcraft/blob/main/docs/gaps.md#L278-L287)). Ties to [#2871](https://github.com/storytold/effectcraft/issues/2871).
- **Dependencies:** none new.
- **Backing:** powermove ratchets work counts in CI and states every fix as a count first ([`perfbench.md L220-L270`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perfbench.md#L220-L270)). Lumit keeps per-platform baselines ([`baseline.rs L5-L16`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-bench/src/baseline.rs#L5-L16)). Cork flags types whose live volume keeps growing at under 1% space and 2.3% time overhead ([Jump & McKinley, POPL 2007](https://doi.org/10.1145/1190216.1190224)).
- **Measure:** the counters are the measurement for S1–S12.

### S1. Cache identity: hash evaluated values as bytes, once per node per revision

- **Practice:** replace `format!("{:?}")` into FNV-64 with a streamed 128-bit hash of raw field bytes. Give each layer, effect and comp a hash of its own evaluated inputs, memoised against the project revision, and build parent keys by folding child hashes. Feed an algorithm version into every key.
- **Files:** `KeyHasher` and `hash_debug` ([`cache.rs L639-L664`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L639-L664)); `key_any` ([`cache.rs L887-L1019`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L887-L1019)); `hash_values` ([`cache.rs L746-L758`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L746-L758)); dependency folding ([`dependencies.rs L44-L72`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache/dependencies.rs#L44-L72)); `comp_content` for preview frames ([`frames.rs L556-L625`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L556-L625)). The disk cache already has a 128-bit `Hash128` ([`disk_cache.rs L566-L587`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/disk_cache.rs#L566-L587)) and a value-based `comp_content_key` ([`disk_cache.rs L2055-L2097`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/disk_cache.rs#L2055-L2097)).
- **Dependencies:** `blake3` 1.8.7 is already in `Cargo.lock` through `craft-doc`; or extend `Hash128`. No new crate is required.
- **Backing:** Lumit's whole cache design, at 0.047 ms a key on its CI baseline. Manim PR #4883 (811.60 → 49.06 ms). darktable's chained hash. Hash-consing makes equality and hashing id operations ([Filliâtre & Conchon 2006](https://doi.org/10.1145/1159876.1159880)). Compositional subtree hashing with a collision bound ([Maziarz et al., PLDI 2021](https://arxiv.org/abs/2105.02856)). rustc found FxHash "relatively slow for longer strings" ([rustc-hash PR #37](https://github.com/rust-lang/rustc-hash/pull/37)).
- **Alternative:** powermove's per-node revision counters need no hashing but only validate frames of the same time ([`perf.md L412-L421`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/perf.md#L412-L421)).
- **Expected effect:** key cost stops scaling with the size of the formatted tree; static layers and precomps hit across their whole span. No figure is claimed.
- **Measure:** key-build time per frame on the benchmark comps; hit rate; pixel-identical output against the reference renderer.

### S2. Cache precomps, and make identical in-flight renders wait

- **Practice:** give a comp source its own key from S1 (comp hash plus local time, scale, bit depth), store its rendered buffer, and route every use through one function. A second request for a key that is already rendering waits for the first.
- **Files:** the `None` for comps ([`cache.rs L927`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L927)); the CPU precomp branch ([`pipeline.rs L968-L1013`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L968-L1013)); the GPU branch ([`walk.rs L381-L421`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L381-L421)); first-insert-wins without waiting ([`cache.rs L280-L300`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L280-L300)); the per-sample request in Advanced 3D ([`adv.rs L142-L153`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv.rs#L142-L153)). Open PR [#3339](https://github.com/storytold/effectcraft/issues/3339) memoises within one frame; issue [#2275](https://github.com/storytold/effectcraft/issues/2275).
- **Dependencies:** none.
- **Backing:** Lumit's nested-comp cache and its pinning of a held precomp for the frame ([`fxops.rs L399-L414`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/fxops.rs#L399-L414)). powermove's comp twins. Demand-driven recomputation with reuse of inner results ([Adapton, PLDI 2014](https://doi.org/10.1145/2594291.2594324)). Stable names so a neighbour's edit does not wipe an entry ([Nominal Adapton, OOPSLA 2015](https://arxiv.org/abs/1503.07792)). Early cutoff when an edit yields the same result ([Build Systems à la Carte, ICFP 2018](https://doi.org/10.1145/3236774)).
- **Guard:** cache only what stayed unchanged, as Flutter does after 3 frames, so an animating precomp does not fill the cache with single-use frames. Flush working buffers of a precomp that gets no key ([Lumit PR #754](https://github.com/luminalmvm/Lumit/pull/754)).
- **Measure:** nested-comp evaluations per frame (S0) on a comp that uses one precomp several times, with frame blending, and as a motion-blurred 3D card.

### S3. Cache effect-stack prefixes and skip unchanged plug-in calls

- **Practice:** key each effect's output by the chained hash of its input and every op up to it. Skip a WASM call whose plug-in, parameters and input hash are unchanged.
- **Files:** `input_key` already names source, masks and the first N effects for time effects ([`cache.rs L777-L785`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L777-L785)); `run_effect_stack` ([`pipeline.rs L798-L941`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L798-L941)); the plug-in call ([`plugin.rs L280-L292`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/plugin.rs#L280-L292)).
- **Dependencies:** none.
- **Backing:** Lumit's per-effect cache. Typst memoises pure wasmi plug-in calls. The MonetDB recycler keeps operator by-products under admission and eviction policies ([Ivanova et al., SIGMOD 2009](https://doi.org/10.1145/1559845.1559879)). Helix chooses per intermediate whether to reuse or recompute, with run-time reductions of up to 19× in its own workloads ([Xin et al., PVLDB 2018](https://arxiv.org/abs/1812.05762)).
- **Measure:** effect invocations per frame while editing the last effect of a stack; plug-in calls per frame on a static layer.

### S4. Admission and eviction by cost, not recency

- **Practice:** evict by staleness × bytes ÷ recompute cost. Admit entries only from committed, non-playback renders. Pin the displayed frame and a window round the playhead.
- **Files:** the layer cache evicts plain LRU to ¾ of budget ([`cache.rs L375-L411`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L375-L411)). The global accountant already ranks across holders by cost per byte over staleness ([`memory.rs L369-L420`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/memory.rs#L369-L420)); the same rule is not used inside the layer cache. Preview-frame eviction has playhead rules ([`frames.rs L330-L375`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L330-L375)).
- **Dependencies:** none.
- **Backing:** Lumit's score. GreedyDual-Size combines locality, size and refetch cost ([Cao & Irani, USITS 1997](https://www.usenix.org/conference/usits-97/cost-aware-www-proxy-caching-algorithms)). LHD needs on average 8× less space than LRU for the same hit rate on its traces ([Beckmann et al., NSDI 2018](https://www.usenix.org/conference/nsdi18/presentation/beckmann)). SIEVE reports up to 63.2% lower miss ratio than ARC on web traces with no lock on hits ([Zhang et al., NSDI 2024](https://www.usenix.org/conference/nsdi24/presentation/zhang-yazhuo)). S3-FIFO reports 6× the throughput of optimised LRU at 16 threads ([Yang et al., SOSP 2023](https://doi.org/10.1145/3600006.3613147)). ARC is scan-resistant, which matters when a playback pass must not flush scrubbed frames ([Megiddo & Modha, FAST 2003](https://www.usenix.org/conference/fast-03/arc-self-tuning-low-overhead-replacement-cache)).
- **Caveat:** the eviction papers measure web and storage traces, not editor workloads.
- **Measure:** hit rate and re-render time on a scripted scrub-then-play session at a fixed budget.

### S5. Pool buffers, and store narrower pixels where output is unchanged

- **Practice:** a pool keyed by width, height and format for the canvas, isolation buffers and cache copies, returned on drop and trimmed under memory pressure. Hand out cache hits as shared `Arc` buffers with copy-on-write, not clones. Keep layer-cache entries in f16, and 8-bit sources in 8-bit, converting at use. Move the GPU working format to `Rgba16Float` where tests show identical output.
- **Files:** pixel type ([`lib.rs L27`](https://github.com/storytold/effectcraft/blob/main/crates/raster/src/lib.rs#L27)); per-frame canvas ([`pipeline.rs L707`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L707)); isolation buffers and the adjustment-layer clone ([`layers.rs L419-L620`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/layers.rs#L419-L620)); cache hits cloned out ([`pipeline.rs L1348-L1390`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L1348-L1390)); the only existing reuse, 4 spare footage buffers ([`pool.rs L155-L167`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/pool.rs#L155-L167)); the existing f16 preview frame ([`f16.rs L18-L51`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames/f16.rs#L18-L51)); GPU format ([`context.rs L113-L126`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/context.rs#L113-L126)).
- **Dependencies:** `half` 2.7.1 is already used. As a separate experiment, set a global allocator (`mimalloc` or `tikv-jemallocator`); none is set today.
- **Backing:** powermove's export buffer numbers. Lumit's work-texture pool: three effects on an 8K layer held six frame-sized textures, about 1 GB, until passes could reuse them ([`lib.rs L82-L95`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-gpu/src/lib.rs#L82-L95)). Object caches that shrink under pressure ([Bonwick, USENIX 1994](https://www.usenix.org/conference/usenix-summer-1994-technical-conference/slab-allocator-object-caching-kernel)). Producer-consumer allocation across threads can grow memory without bound in some allocators ([Hoard, ASPLOS 2000](https://doi.org/10.1145/378993.379232)); EffectCraft allocates on one rayon thread and frees on another. The allocator alone changed TPC-DS throughput by 2.7× on a 4-socket server ([Durner et al., DaMoN 2019](https://arxiv.org/abs/1905.01135)). Half is lossless back to float, covers about 6.0×10⁻⁸ to 6.5×10⁴, and is the GPU's fp16 format ([OpenEXR technical introduction](https://openexr.com/en/latest/TechnicalIntroduction.html)).
- **Caveat:** no paper was found on error from repeated compositing in half precision. Keep f32 for accumulation (motion blur sums, depth) and prove f16 storage with the existing render tests.
- **Measure:** allocations and bytes per frame (S0); peak RSS on export; byte-identical or tolerance-bounded output.

### S6. Bound export memory and put every store under one governor

- **Practice:** admit frames to export by an estimate of peak bytes, with a bounded queue between render and encode. Register the GOP caches, WASM instances, animated images, `sampleImage` cache, roto cache and GPU pools with the accountant, and give each an eviction callback. Cap the WASM instance pool.
- **Files:** `map_frames_while` ([`pipeline.rs L205-L235`](https://github.com/storytold/effectcraft/blob/main/crates/export/src/pipeline.rs#L205-L235)); the accountant's `MemoryHolder` ([`memory.rs L163-L181`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/memory.rs#L163-L181)); the unregistered stores listed in section 2.2; the Render Queue's two caches ([`render_queue.rs L58-L73`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/render_queue.rs#L58-L73)). Issues [#4298](https://github.com/storytold/effectcraft/issues/4298), [#897](https://github.com/storytold/effectcraft/issues/897), [#2392](https://github.com/storytold/effectcraft/issues/2392).
- **Dependencies:** rayon 1.12 has no bounded-queue primitive, so the cap sits in front of the pool (a semaphore or bounded channel); see [rayon issue #1054](https://github.com/rayon-rs/rayon/issues/1054).
- **Backing:** Lumit's in-flight caps and single ledger (PRs #748, #842, #929). powermove's weighted governor. Remotion's free-RAM budget. Parallel schedules can stay within serial space plus a term per worker, against serial space times the worker count ([Blelloch, Gibbons & Matias, JACM 1999](https://doi.org/10.1145/301970.301974)). A thread that has allocated its quota yields ([Narlikar & Blelloch, TOPLAS 1999](https://doi.org/10.1145/314602.314607)). A DAG's worst-case memory peak can be computed and bounded by added ordering edges ([Marchal et al., IPDPS 2018](https://doi.org/10.1109/IPDPS.2018.00030)).
- **Measure:** peak RSS and VRAM over a long export at 1080p and 4K, with the frame count in flight logged.

### S7. Keep GPU frames on the GPU

- **Practice:** stop reading the canvas back for a CPU step when the step can be scheduled before or after the GPU segment. Make unavoidable readbacks asynchronous and pooled. Show GPU frames without readback on the desktop. Submit GPU work periodically inside long frames.
- **Files:** readback and re-upload on a CPU step ([`walk.rs L68-L74`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L68-L74)); desktop display readback ([`frames.rs L513-L520`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L513-L520)); readback and upload staging ([`context.rs L2302-L2312`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/context.rs#L2302-L2312), [`upload.rs L14-L60`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/upload.rs#L14-L60)). Issues [#3731](https://github.com/storytold/effectcraft/issues/3731), [#4079](https://github.com/storytold/effectcraft/issues/4079).
- **Dependencies:** wgpu 30.0.1 is kept; this is how it is used. egui is patched to a fork ([`Cargo.toml L243-L253`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L243-L253)), which is where a shared-texture display path would land.
- **Backing:** with transfer time counted, a GPU kernel can take 2 to 50× longer than its processing time alone ([Gregg & Hazelwood, ISPASS 2011](https://doi.org/10.1109/ISPASS.2011.5762730)). A runtime that owns the data and keeps it on the device gave a 5× throughput gain in its test ([PTask, SOSP 2011](https://doi.org/10.1145/2043556.2043579)). Lumit and powermove both present without readback. Bevy's pooled asynchronous readback; Ruffle's periodic flush; wgpu's `StagingBelt` reuses upload chunks ([belt.rs](https://github.com/gfx-rs/wgpu/blob/trunk/wgpu/src/util/belt.rs)).
- **Measure:** CPU↔GPU bytes per frame (S0) on the comps in [#3731](https://github.com/storytold/effectcraft/issues/3731).

### S8. Build per-frame resources once across motion-blur samples

- **Practice:** build geometry, textures and shadow maps that do not change within the shutter once per frame. Accumulate samples into a running sum.
- **Files:** per-sample scene build ([`scene.rs L1080-L1167`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv/scene.rs#L1080-L1167)); the sample loop ([`adv.rs L97-L203`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv.rs#L97-L203)). PR [#4180](https://github.com/storytold/effectcraft/issues/4180) already does this for the camera.
- **Dependencies:** none.
- **Backing:** Lumit redraws one texture per sample and keeps a running sum; 32 whole-composite samples at 4K had cost 2 GB before ([`composite.rs L1225-L1240`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-gpu/src/composite.rs#L1225-L1240)). powermove, by contrast, re-rasterises every layer per sample ([`motion.md L10-L43`](https://github.com/iterative-computer/powermove/blob/main/docs/engine/motion.md#L10-L43)).
- **Measure:** scene builds per frame and frame time on a motion-blurred Advanced 3D comp.

### S9. Interactive latency: cancel, reuse across scale, refine when idle

- **Practice:**
  1. Give each viewer an epoch; check it at layer and effect boundaries so a superseded render stops.
  2. Drop a comp's queued jobs when its tab is no longer active.
  3. While dragging, keep showing the cached full-scale frame scaled or cropped, or key layer buffers so a lower scale can be derived from a cached higher one.
  4. After a short idle, run a full-quality "settle" render that gives way to interaction.
  5. Share structure between project versions so an edit does not copy its comp.
- **Files:** cancel flag readers ([`frames.rs L2304-L2308`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L2304-L2308)); queue retention rules ([`frames.rs L1669-L1701`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L1669-L1701)); adaptive resolution ([`viewer_frames.rs L108-L112`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/app/viewer_frames.rs#L108-L112)); scale in the key ([`cache.rs L934`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L934)); playback scale that never steps back up ([`prefetch.rs L557-L581`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/app/prefetch.rs#L557-L581)); the edit path ([`edit.rs L32-L80`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/session/edit.rs#L32-L80)). Issue [#4185](https://github.com/storytold/effectcraft/issues/4185).
- **Dependencies:** none required. Structural sharing would use a persistent-collection crate or `Arc` per layer.
- **Backing:** Lumit's epochs and adaptive controller ([`realtime.rs L1-L29`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-bridge/src/realtime.rs#L1-L29)). powermove's settle slices and zoom-stable surface. At 225 ms of lag, movement time rose 64% and errors 214% ([MacKenzie & Ware, CHI 1993](https://doi.org/10.1145/169059.169431)). Users notice improvement well below 10 ms, and low-fidelity feedback first is the proposed answer ([Ng et al., UIST 2012](https://doi.org/10.1145/2380116.2380174)). Show a crude image at once and refine while idle ([Bergman et al., SIGGRAPH 1986](https://doi.org/10.1145/15922.15889)). Pick detail per object to hit a frame time ([Funkhouser & Séquin, SIGGRAPH 1993](https://doi.org/10.1145/166117.166149)).
- **Measure:** time from an edit to the first changed pixel, and renders completed but never shown, on a scripted drag.

### S10. Decode: in-order requests, shared entries, no thread per frame

- **Practice:** serve lane requests for one file in presentation order, size the GOP window to the lanes, decode once into a form both the plain and masked paths can use, and run read-ahead on the decode pool.
- **Files:** seek and restart rules ([`craft_source.rs L1994-L2026`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/craft_source.rs#L1994-L2026)); the GOP window ([`craft_source.rs L1755-L1771`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/craft_source.rs#L1755-L1771)); thread per read-ahead frame ([`pool.rs L1655-L1676`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/pool.rs#L1655-L1676)); separate float and 8-bit entries ([`pipeline.rs L1106-L1108`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L1106-L1108)). Hardware decode is gap 15 ([`gaps.md L74`](https://github.com/storytold/effectcraft/blob/main/docs/gaps.md#L74)).
- **Dependencies:** `craft-video` (pure Rust) stays. Hardware decode conflicts with `unsafe_code = "forbid"` and is out of this spec's scope.
- **Backing:** powermove's V1 fix for per-frame seeking on long-GOP footage (135.7 → 10.8–13.1 s for 10 s of footage, PR #186). libopenshot stopped requesting frames behind the playhead (PR #179). Lumit decodes at shown size and reuses the last decode when the plan is unchanged ([`headless.rs L12-L19`](https://github.com/luminalmvm/Lumit/blob/main/crates/lumit-render/src/headless.rs#L12-L19)).
- **Measure:** decoder resets per 100 frames during lane-fed preview of a long-GOP 4K file.

### S11. WASM plug-ins: fewer copies, then a compiled runtime

- **Practice:** first remove copies in the ABI (write the frame into guest memory once, read the result once, no fallback clone). Then benchmark a compiling runtime against wasmi on EffectCraft's own plug-ins. Split a frame into tiles across instances.
- **Files:** the host ([`wasm.rs L149-L201`](https://github.com/storytold/effectcraft/blob/main/crates/plugin/src/wasm.rs#L149-L201)); the fallback clone ([`plugin.rs L705`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/plugin.rs#L705)); wasmi pin ([`Cargo.toml L88`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L88)). Issue [#3206](https://github.com/storytold/effectcraft/issues/3206).
- **Dependencies:** wasmi 2.0.0 today, with `portable-dispatch`. The candidate is Wasmtime (Cranelift); whether its embedding fits the workspace's `unsafe_code = "forbid"` rule has to be checked.
- **Backing:** Stitch's table: Wasmtime 12807, Stitch 2950, Wasmi 788 on Mac. wasmi's own 0.32 rewrite roughly doubled CoreMark. Compiled Wasm in browsers ran 45% to 55% slower than native on SPEC CPU ([Jangda et al., USENIX ATC 2019](https://arxiv.org/abs/1901.09056)). Standalone runtimes ranged from 1.59× to 9.57× slower than native ([Wang, IISWC 2022](https://doi.org/10.1109/IISWC55918.2022.00028)). A cheap compiler tier ran an order of magnitude faster than interpretation in its database test ([Copy-and-Patch, OOPSLA 2021](https://arxiv.org/abs/2011.13127)).
- **Caveat:** no abstract read measures wasmi 2.x, and no project was found that published before-and-after numbers for a wasmi-to-Wasmtime switch.
- **Measure:** ms per plug-in call and bytes copied per call at 1080p and 4K.

### S12. Regions, SIMD and build flags

- **Practice:** carry a region of interest through the CPU path and the layer key so off-screen and small layers do not render at comp size. Write the hot per-pixel loops (premultiply, over, blur passes, f32↔f16↔u8 conversion) with explicit lanes. Ship a build with a higher `target-cpu` baseline or runtime dispatch.
- **Files:** ROI is absent from the layer key ([`cache.rs L955-L961`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L955-L961)); the GPU declines ROI frames ([`walk.rs L30-L33`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L30-L33)); PR [#4135](https://github.com/storytold/effectcraft/issues/4135); the build profile ([`Cargo.toml L169-L238`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L169-L238)).
- **Dependencies:** a safe SIMD crate; `pulp` 0.22.3 is already in the lock file transitively. `std::simd` is nightly-only.
- **Backing:** ispc reports up to 35× on 4 cores against serial C++ ([Pharr & Mark, InPar 2012](https://doi.org/10.1109/InPar.2012.6339601)). tiny-skia notes that Skia's pipeline without vector extensions is 15–30 times slower ([README](https://github.com/linebender/tiny-skia/blob/main/README.md)). Fusion with overlapped tiling was up to 1.81× better than hand-tuned Halide ([PolyMage, ASPLOS 2015](https://doi.org/10.1145/2694344.2694364)). Line-buffered pipelines hold each intermediate in a few scanlines ([Darkroom, SIGGRAPH 2014](https://doi.org/10.1145/2601097.2601174)). ThorVG's dirty-region lists and libvips' demand-driven regions.
- **Measure:** pixels rendered per frame against pixels shown; per-kernel throughput in the bench.

## 6. Rendering dependencies and what the spec does with each

| Dependency (version on main) | Used for | Spec |
|---|---|---|
| wgpu / naga 30.0.1 | GPU compositor, viewer | Keep. Change format and readback use (S5, S7) |
| rayon 1.12.0 | Row loops, frame pools | Keep. Put admission control in front of it (S6) |
| wasmi 2.0.0 | WASM plug-ins | Reduce copies; benchmark Wasmtime as a replacement (S11) |
| craft-video 0.1.0 (git) | All video decode and encode, pure Rust | Keep. Change request order and caching round it (S10) |
| image 0.25.10, exr 1.74.2, craft-* readers | Stills | No change |
| lz4_flex 0.14.0 | Disk cache payloads | No change |
| half 2.7.1 | f16 preview frames | Extend to layer-cache storage (S5) |
| blake3 1.8.7 (transitive) | Documents | Candidate hasher for S1 |
| Own CPU rasteriser (`effectcraft-raster`) | All CPU pixels | Add pooling and explicit SIMD (S5, S12) |
| System allocator | Everything | Benchmark mimalloc or jemalloc (S5) |
| egui / eframe 0.37.0 (patched fork) | UI, viewer texture | Display path without readback (S7) |
| boa_engine 0.22.0 | Expressions | Not studied. Lumit's fix (engine built once) is the pointer |

Versions are from `Cargo.toml` and `Cargo.lock` on main ([`Cargo.toml L6-L253`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L6-L253)).

## 7. Parallel deep research additions

One Parallel run (pro-fast) was given the engine facts, the competitor findings and the papers already in hand, and asked for the prior art behind each change. It says of itself that it is a partial report: it fully examined 12 primary sources and lists the rest as leads. What it adds:

- **Nuke's cache identity is the closest production precedent for S1 and S2.** An op's hash combines its input hashes with knob values evaluated for the output context (frame, view, proxy). An unanimated generator shares one result across frames. Nuke keeps an in-memory cache when data would otherwise be generated twice or more, and the Viewer and DiskCache use the op hash as the file key ([Foundry, Op Hashing & Caching](https://learn.foundry.com/nuke/developers/latest/ndkdevguide/advanced/hashing.html)).
- **Not every intermediate should be cached (a limit on S3 and S4).** Nuke keeps its Viewer cache apart from the row-processing cache, evicts rows partly by how slow the op is, and warns that top-down rendering may store a whole image before downstream use ([Foundry, 2D Architecture](https://learn.foundry.com/nuke/developers/latest/ndkdevguide/2d/architecture.html)).
- **Rows pulled upstream and processed in place (S5, S12).** The same document describes pulling rows on demand and in-place processing that keeps rows hot in CPU caches, which is why full-canvas isolation buffers are avoidable.
- **Hasher choice for S1.** xxHash's XXH3 has a 128-bit variant and published throughput tables ([xxHash](https://github.com/Cyan4973/xxHash)). No compositor-specific collision study was found.
- **Cross-thread frees (S5).** snmalloc is designed for the producer-consumer pattern, returning memory to the allocating thread by message passing ([Chisnall et al., ISMM 2019](https://doi.org/10.1145/3315573.3329980)).
- **wasmi 2.0 is not a fixed baseline (S11).** Its author reports that the earlier SIMD cell representation cost roughly 5–10% through extra memory traffic and that 2.0 removes that penalty. It is not a comparison with a JIT or with image kernels ([Wasmi 2.0](https://wasmi-labs.github.io/blog/posts/wasmi-v2.0)).
- **After Effects (S2, S6).** The SDK documents concurrent frame rendering with a thread-safety contract and a shared Compute Cache for intermediate results ([Multi-Frame Rendering](https://ae-plugins.docsforadobe.dev/effect-details/multi-frame-rendering-in-ae), [Compute Cache API](https://github.com/docsforadobe/after-effects-plugin-guide/blob/master/docs/effect-details/compute-cache-api.md)). Adobe publishes no byte-admission formula and no persistent-cache key schema ([Memory and storage](https://helpx.adobe.com/after-effects/using/memory-storage.html)).
- **Pacing (S9).** Deadline-aware GPU scheduling exists as patent prior art ([US11847492B2](https://patents.google.com/patent/US11847492B2/en)), and frame callbacks are not reliable presentation timestamps ([Paalanen, wayland-devel 2016](https://lists.freedesktop.org/archives/wayland-devel/2016-March/027465.html)). Use supersession tokens for stale work and presentation feedback for pacing.
- **Benchmark design for S12.** Blend2D's performance page measures whole raster pipelines across back ends, not SIMD width alone ([Blend2D](https://blend2d.com/performance.html)).
- **Arithmetic on the reported crash.** 16 frames at about 1.4 GB each is about 22.4 GB of working memory.

The run found no published ranking of content hashes against revision counters against dependency tracking. Its advice is to combine them: cheap change detection to avoid re-deriving keys, and content identity where reuse across time or across uses matters. It also found no matched f16-against-f32 compositing measurement, no full peak-byte admission algorithm, and no current image benchmark across WASM runtimes.

## 8. Not found

- **A measured f32-to-f16 switch** in a compositor outside round 1's projects, or a paper on error from repeated compositing in half precision.
- **A project that switched wasmi to Wasmtime** and published its own before-and-after numbers, or any paper measuring wasmi 2.x.
- **A rayon back-pressure fix with numbers.** Only the open issues.
- **Papers on SIMD alpha blending, WebRender picture caching, or asynchronous readback in wgpu-style APIs.**
- **The method behind powermove's comparison with After Effects.** The README numbers have none in the repo.
- **Lumit's render-pipeline docs** (`docs/06-RENDER-PIPELINE.md`) that its code cites; they are not in the public repo.
- **A WASM plug-in host in either competitor.**
- **Any public thread about EffectCraft's render speed** on X, Reddit, Hacker News, YouTube or TikTok.
- **The cause of the regression** users describe after 0.25.1 ([#4171](https://github.com/storytold/effectcraft/issues/4171)).
- **FilmCraft's render path.** It was not read.
- **Eviction-policy evidence on editor workloads.** The cited papers use web and storage traces.

Local copies: `RESEARCH/EFFECTCRAFT_RENDER_SPEED_ROUND2.md` and the full Parallel report `RESEARCH/EFFECTCRAFT_RENDER_SPEED_PARALLEL_REPORT_ROUND2.md`.


## Comment by matthewdonsemail-lab 2026-11-30T17:26:43Z
# Render speed: files to change, tests, and the measurable baseline

This follows the round-2 spec above (S0–S12). It lists every file the work touches, what changes there, the test that proves it, and the evidence behind it. Links point to main @ `3e98b237`.

## How the work is judged

- **Baseline project:** a real production comp, the Kinahan true-crime film (`kinahan-true-crime.ecproj`, many precomps, stacked effects, 3D, motion blur, footage). The Render Queue currently estimates about 3 hours for a short clip. The same project, frame range, output module and machine are rendered before and after.
- **What is recorded:** wall time for the range, peak process memory, and the S0 work counters (bytes and buffers allocated per frame, layer-cache hits and misses, key-build time, nested-comp evaluations per frame, CPU↔GPU bytes).
- **Correctness gate:** every frame of the range must match the pre-change render. A change that speeds the render and alters pixels fails.
- **Evidence rule:** each changed block carries a code comment naming its spec item and source, for example `// #4301 S2: one render per precomp key. See Lumit realise.rs L731-L777; Adapton (PLDI 2014).`

## First PR: S0, S1, S2, S6

These four go first because the baseline project exercises all of them, S1 is required by S2, and S6 is the crash users report.

| Spec | File | Change | Unit test |
|---|---|---|---|
| S0 | [`memory.rs L163-L181`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/memory.rs#L163-L181) | Add per-frame work counters next to the accountant: bytes and buffers allocated, cache hits and misses, key-build time, nested-comp evaluations | Counters read zero on an empty comp and exact known values on a fixed two-layer comp |
| S0 | [`pipeline.rs L673-L733`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L673-L733) | Count each canvas and intermediate allocation in `comp_frame_cpu` | Covered by the counter test above |
| S0 | [`gaps.md L278-L287`](https://github.com/storytold/effectcraft/blob/main/docs/gaps.md#L278-L287) | Record the baseline numbers the gap asks for | none (docs) |
| S1 | [`cache.rs L639-L664`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L639-L664) | Replace the byte-at-a-time FNV-64 `KeyHasher` fed by `format!("{:?}")` with a streamed 128-bit hash of raw field bytes, plus an algorithm version | Equal content gives equal keys; one changed property gives a different key; the key does not depend on `Debug` output |
| S1 | [`cache.rs L746-L758`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L746-L758) | `hash_values`: hash evaluated values as bytes | A property animated elsewhere but constant over a span keeps one key across the span |
| S1 | [`cache.rs L887-L1019`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L887-L1019) | `key_any`: build the layer key from per-node hashes memoised against the project revision | Key-build time counter drops to near zero on the second frame of an unchanged project |
| S1 | [`dependencies.rs L129-L201`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache/dependencies.rs#L129-L201) | Fold a referenced layer's or precomp's stored hash, not a recursive re-format | A layer referencing a precomp gets a new key when a child of that precomp changes, and only then |
| S1 | [`disk_cache.rs L2047-L2053`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/disk_cache.rs#L2047-L2053) | Layer disk key takes the new 128-bit key; bump the renderer version so old entries are not read | Old-version entries are ignored, not misread |
| S2 | [`cache.rs L925-L928`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L925-L928) | Return a key for comp sources: comp hash, local time, scale, bit depth | A precomp used twice gets one key; two different precomps get two |
| S2 | [`pipeline.rs L968-L1013`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L968-L1013) | CPU precomp branch: look up and store the nested comp's buffer; frame blending requests two keys | Nested-comp evaluations counter is 1 for a precomp used N times; output is pixel-identical to the uncached render |
| S2 | [`cache.rs L280-L300`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L280-L300) | A second request for a key already rendering waits for the first | Two concurrent requests for one key cause one render |
| S2 | [`walk.rs L381-L421`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L381-L421) | GPU precomp branch uses the same key and cache | GPU and CPU outputs still match within the existing tolerance |
| S2 | [`adv.rs L142-L153`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv.rs#L142-L153) | A motion-blurred precomp card asks the cache per sample time | Evaluations equal the number of distinct sample times, not samples × uses |
| S6 | [`pipeline.rs L205-L235`](https://github.com/storytold/effectcraft/blob/main/crates/export/src/pipeline.rs#L205-L235) | Replace the uncapped `into_par_iter().collect()` with admission by estimated peak bytes and a bounded queue to the encoder | Frames in flight never exceed the cap; output order and bytes are unchanged |
| S6 | [`render_queue.rs L58-L73`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/render_queue.rs#L58-L73) | Pass the session budget to the export admission control | Render Queue run respects a small test budget |

Open PR [#3339](https://github.com/storytold/effectcraft/issues/3339) already memoises a nested comp within one frame. The S2 work builds on it or supersedes it; that is stated in the new PR.

## Later PRs

| Spec | File | Change |
|---|---|---|
| S3 | [`cache.rs L777-L785`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L777-L785), [`pipeline.rs L798-L941`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L798-L941) | Cache each effect's output by chained hash; edit of the last effect re-runs only that effect |
| S3 | [`plugin.rs L280-L292`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/plugin.rs#L280-L292) | Skip a WASM call whose plug-in, parameters and input hash are unchanged |
| S4 | [`cache.rs L375-L411`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L375-L411) | Evict by staleness × bytes ÷ recompute cost; admit only from committed renders |
| S5 | [`lib.rs L27`](https://github.com/storytold/effectcraft/blob/main/crates/raster/src/lib.rs#L27), [`pipeline.rs L707`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L707), [`layers.rs L419-L620`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/layers.rs#L419-L620) | Buffer pool keyed by size and format; shared buffers with copy-on-write in place of clones |
| S5 | [`pipeline.rs L1348-L1390`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L1348-L1390), [`f16.rs L18-L51`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames/f16.rs#L18-L51) | Cache hits handed out without a clone; f16 storage for layer-cache entries |
| S5 | [`context.rs L113-L126`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/context.rs#L113-L126) | `Rgba16Float` working textures where output is unchanged |
| S6 | [`craft_source.rs L60-L64`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/craft_source.rs#L60-L64), [`wasm.rs L149-L161`](https://github.com/storytold/effectcraft/blob/main/crates/plugin/src/wasm.rs#L149-L161), [`gif_anim.rs L17-L29`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/gif_anim.rs#L17-L29), [`sample.rs L29-L39`](https://github.com/storytold/effectcraft/blob/main/crates/expr/src/sample.rs#L29-L39), [`roto.rs L258-L291`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/roto.rs#L258-L291) | Register each store with the accountant and give it an eviction callback; cap the WASM instance pool |
| S7 | [`walk.rs L68-L74`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L68-L74), [`frames.rs L513-L520`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L513-L520) | No readback for a CPU step that can run before or after the GPU segment; display without readback |
| S8 | [`scene.rs L1080-L1167`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv/scene.rs#L1080-L1167), [`adv.rs L97-L203`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/three_d/adv.rs#L97-L203) | Build scene and shadow maps once per frame; running-sum accumulation |
| S9 | [`frames.rs L1669-L1701`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L1669-L1701), [`frames.rs L2304-L2308`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/frames.rs#L2304-L2308) | Epoch token checked at layer and effect boundaries; drop an inactive tab's queued jobs |
| S9 | [`viewer_frames.rs L108-L112`](https://github.com/storytold/effectcraft/blob/main/crates/ui-egui/src/app/viewer_frames.rs#L108-L112), [`cache.rs L934`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L934) | Reuse the full-scale frame while dragging instead of re-keying every layer |
| S9 | [`edit.rs L32-L80`](https://github.com/storytold/effectcraft/blob/main/crates/engine/src/session/edit.rs#L32-L80) | Share structure between project versions so an edit does not copy its comp |
| S10 | [`craft_source.rs L1994-L2026`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/craft_source.rs#L1994-L2026), [`pool.rs L1655-L1676`](https://github.com/storytold/effectcraft/blob/main/crates/media/src/pool.rs#L1655-L1676), [`pipeline.rs L1106-L1108`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/pipeline.rs#L1106-L1108) | In-order requests per file; read-ahead on the decode pool; one decoded entry for plain and masked use |
| S11 | [`wasm.rs L164-L201`](https://github.com/storytold/effectcraft/blob/main/crates/plugin/src/wasm.rs#L164-L201), [`plugin.rs L705`](https://github.com/storytold/effectcraft/blob/main/crates/effects/src/plugin.rs#L705), [`Cargo.toml L88`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L88) | Remove per-call copies; benchmark a compiled runtime against wasmi |
| S12 | [`cache.rs L955-L961`](https://github.com/storytold/effectcraft/blob/main/crates/render/src/cache.rs#L955-L961), [`walk.rs L30-L33`](https://github.com/storytold/effectcraft/blob/main/crates/gpu/src/walk.rs#L30-L33), [`Cargo.toml L169-L238`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L169-L238) | Region of interest in the CPU path and key; explicit SIMD in hot loops; build flags |

## Outside this work

- **Hardware video decode.** It conflicts with `unsafe_code = "forbid"` ([`Cargo.toml L157-L158`](https://github.com/storytold/effectcraft/blob/main/Cargo.toml#L157-L158)) and is tracked as gap 15 ([`gaps.md L74`](https://github.com/storytold/effectcraft/blob/main/docs/gaps.md#L74)).
- **Replacing wasmi** before the copy removal and a benchmark on real plug-ins (S11).
- **FilmCraft.** A separate codebase; not read.


## Comment by matthewdonsemail-lab 2026-11-30T17:30:54Z
# Render speed: overlap with the known-issues list (#4226)

The known-issues list ([#4226](https://github.com/storytold/effectcraft/issues/4226), updated 2026-11-28, release 0.25.1) has ten rows in the areas the round-2 spec touches. Each is mapped here to its spec item and to the fixes that already exist, so the render-speed work builds on them and does not repeat them.

| Known issue (#4226 row) | Status there | Existing fixes | Spec item | What the render-speed work does |
|---|---|---|---|---|
| Timeline playback and RAM caching much slower in 0.25.1: the decoder resets to a keyframe on most frames ([#4171](https://github.com/storytold/effectcraft/issues/4171), [#4195](https://github.com/storytold/effectcraft/issues/4195)) | Waiting to merge | [#4196](https://github.com/storytold/effectcraft/issues/4196), now merged | S10 | Take it as done. Re-measure decoder resets on the baseline before touching decode |
| Inactive comp tabs keep caching and slow the active comp; Trim Comp to Work Area discards valid cache ([#3316](https://github.com/storytold/effectcraft/issues/3316), [#4185](https://github.com/storytold/effectcraft/issues/4185)) | Not fixed yet | none | S9, S1 | S9 drops an inactive tab's queued jobs. With S1's content keys a work-area change alters no key, so no frame is discarded |
| Preview lags, stutters or freezes after adding video or effects, or with expression-driven cameras ([#2079](https://github.com/storytold/effectcraft/issues/2079), [#3710](https://github.com/storytold/effectcraft/issues/3710), [#4179](https://github.com/storytold/effectcraft/issues/4179)) | Partly fixed | [#2795](https://github.com/storytold/effectcraft/issues/2795), [#3401](https://github.com/storytold/effectcraft/issues/3401), [#3737](https://github.com/storytold/effectcraft/issues/3737) merged; [#4180](https://github.com/storytold/effectcraft/issues/4180) open | S1, S2, S8, S9 | S1 and S2 remove repeated work per frame. S8 builds on [#4180](https://github.com/storytold/effectcraft/issues/4180) and does not redo it |
| Preview caching uses excessive RAM or disk, sometimes out of memory ([#2421](https://github.com/storytold/effectcraft/issues/2421), [#1517](https://github.com/storytold/effectcraft/issues/1517), [#3874](https://github.com/storytold/effectcraft/issues/3874)) | Partly fixed | [#1550](https://github.com/storytold/effectcraft/issues/1550), [#3047](https://github.com/storytold/effectcraft/issues/3047), [#3301](https://github.com/storytold/effectcraft/issues/3301) merged | S4, S5, S6 | S6 registers the stores [#3301](https://github.com/storytold/effectcraft/issues/3301)'s single budget does not cover (GOP caches, WASM instances, animated images, `sampleImage`, roto). S5 halves stored layer bytes |
| Render Queue and CLI exports run mostly on the CPU; Auto picks Software when the GPU is faster ([#2240](https://github.com/storytold/effectcraft/issues/2240), [#3706](https://github.com/storytold/effectcraft/issues/3706)) | Next release | [#3737](https://github.com/storytold/effectcraft/issues/3737), [#3724](https://github.com/storytold/effectcraft/issues/3724) merged; [#3732](https://github.com/storytold/effectcraft/issues/3732), [#3734](https://github.com/storytold/effectcraft/issues/3734), [#1840](https://github.com/storytold/effectcraft/issues/1840) open | S0, S7 | S0 extends the timing log of [#3724](https://github.com/storytold/effectcraft/issues/3724) with work counters. S7 removes the readbacks that make the GPU path lose |
| `effectcraft-cli render` keeps decoded frames up to about 80% of RAM, out-of-memory kills | Partly fixed | [#1763](https://github.com/storytold/effectcraft/issues/1763), [#3458](https://github.com/storytold/effectcraft/issues/3458), [#4167](https://github.com/storytold/effectcraft/issues/4167) merged; [#3027](https://github.com/storytold/effectcraft/issues/3027) open | S6 | A frame cap already exists (`EFFECTCRAFT_CPU_INFLIGHT`, and Auto's cap after a switch to CPU). S6 makes admission by estimated bytes the default path where `map_frames_while` still runs uncapped, and reuses that code |
| Export crashes, hangs at 0%, or reads 770+ GB of disk on multi-scene PSD projects ([#1215](https://github.com/storytold/effectcraft/issues/1215), [#4036](https://github.com/storytold/effectcraft/issues/4036)) | Partly fixed | [#2662](https://github.com/storytold/effectcraft/issues/2662) merged | S2, S6 | S2 stops a PSD precomp being re-rendered, and its sources re-read, on every use. S6 bounds memory |
| GPU compositing retires or fails on long full-resolution renders; GPU memory keeps growing ([#4079](https://github.com/storytold/effectcraft/issues/4079)) | Partly fixed | [#1326](https://github.com/storytold/effectcraft/issues/1326), [#1523](https://github.com/storytold/effectcraft/issues/1523), [#1550](https://github.com/storytold/effectcraft/issues/1550) merged | S6, S7 | Put the GPU pools under the accountant and submit GPU work periodically inside long frames |
| WASM plug-ins run single-threaded on wasmi, ignore `time`; helpers freeze the UI | In progress | [#4119](https://github.com/storytold/effectcraft/issues/4119) (wasmtime, Cranelift, SIMD, multi-core), [#1996](https://github.com/storytold/effectcraft/issues/1996), [#3664](https://github.com/storytold/effectcraft/issues/3664) open | S3, S11 | Do not start a second runtime change. S11 is limited to removing per-call copies and benchmarking [#4119](https://github.com/storytold/effectcraft/issues/4119) on real plug-ins. S3's skip of unchanged calls must respect [#1996](https://github.com/storytold/effectcraft/issues/1996): a time-dependent plug-in is never skipped across frames |
| Puppet Pin tool freezes or slows the UI on PSDs and precomps ([#2120](https://github.com/storytold/effectcraft/issues/2120), [#2516](https://github.com/storytold/effectcraft/issues/2516)) | Waiting to merge | [#3066](https://github.com/storytold/effectcraft/issues/3066), [#3144](https://github.com/storytold/effectcraft/issues/3144), [#3986](https://github.com/storytold/effectcraft/issues/3986) open | S2 | Not redone. S2's precomp cache removes the repeated nested render under the overlay |
| `.glb` / `.fbx` models lag heavily in the viewport ([#3686](https://github.com/storytold/effectcraft/issues/3686), [#3803](https://github.com/storytold/effectcraft/issues/3803)) | Partly fixed | [#2955](https://github.com/storytold/effectcraft/issues/2955), [#2965](https://github.com/storytold/effectcraft/issues/2965) merged | S8 | Scene and shadow maps built once per frame |
| Roto Brush: SAM 2 six times slower on Vulkan than DX12 | Not fixed yet | none | outside | Not a compositor-cache problem; left alone |

## Changes to the first PR because of this list

- **S6 is narrower than first written.** [#1763](https://github.com/storytold/effectcraft/issues/1763) and [#3458](https://github.com/storytold/effectcraft/issues/3458) already cap CPU frames in flight in some cases. The first PR extends that path to the uncapped branch and adds the byte estimate and bounded encoder queue; it does not add a second mechanism.
- **S2 starts from [#3339](https://github.com/storytold/effectcraft/issues/3339).** That open PR memoises a nested comp within one frame. The first PR builds on it or supersedes it, and says which.
- **The first PR's description lists every #4226 row it affects**, with the before and after measurement for each one the Kinahan baseline can show.
- **Rows with an open fix by someone else are not reimplemented:** [#4180](https://github.com/storytold/effectcraft/issues/4180), [#4119](https://github.com/storytold/effectcraft/issues/4119), [#4135](https://github.com/storytold/effectcraft/issues/4135), [#3066](https://github.com/storytold/effectcraft/issues/3066), [#3144](https://github.com/storytold/effectcraft/issues/3144), [#3027](https://github.com/storytold/effectcraft/issues/3027).


## Comment by matthewdonsemail-lab 2026-11-30T19:11:31Z
## How the first render-speed PR is being measured (#4303)

This comment explains in plain terms how PR #4303 (S0, S1, S2, S6) is tested against the real production project, the Kinahan true-crime film. Results follow in a second comment once the runs finish.

### What "a render" means here

- **Same project, same path as an export.** The command-line app opens the saved project without a window, loads the three WebAssembly plug-ins the project uses (FilmMatch, Displacer, Chromatic), adds the **main comp** (`Kinahan 9x16`, 1080×1920, 30 fps, 62 s) to the Render Queue and renders it. That is the same engine path as pressing Render in the app's Render Queue.
- **Settings:** Best quality, Full resolution, motion blur and frame blending on for the layers that ask for them. The project's own renderer is used, which for this project is the CPU compositor ("Software Rendering").
- **Not the whole film per run.** One run of all 62 s takes over an hour, so each run renders a one-second slice: 30 frames.
- **PNG, not H.264.** Frames are written as PNG so every pixel can be compared. An H.264 file would add its own compression and hide differences.
- **Read-only.** The project file is opened, never saved.

### Before and after

- **Before:** a release build of the CLI from `main`.
- **After:** a release build of the PR branch, which is `main` plus the two PR commits.
- Same machine, same project, same frames, nothing else rendering. Each pair runs back to back, after a warm-up run, so the disk cache treats both alike.

### What is recorded

- **Wall time** for the 30 frames.
- **Peak memory:** the most RAM the process held at once, both working set and private bytes, sampled 4 times a second.
- **Work counters (new in S0)**, per frame: buffers allocated, layer-cache hits and misses, time spent building cache keys, nested comps rendered and reused, and waits for a render already running. They appear in the export's timing line from #3724.
- **Pixel check:** a SHA-256 hash of every PNG. Every after-frame must be byte-identical to its before-frame. A change that is faster but alters pixels fails. Two before runs were first checked against each other and matched byte for byte, so the render is deterministic and the check is valid.

### The two slices, and why

1. **10.0–11.0 s (beat P02, the Google search).** This is the general speed test. Its precomp has moving 3D cameras and is drawn once, so S2 (the precomp cache) has nothing to reuse here. Any gain comes from S1 (cheaper cache keys).
2. **44.5–45.5 s (beat P08, the family tree).** This is the test for S2. A survey of the project found 113 precomp layers:

   | Precomp layers | Count |
   |---|---|
   | Collapse Transformations on | 99 |
   | Story beats P01–P10, plus P07's MTK (animated) | 11 |
   | Flattened and fully static | 3 |

   - **Collapsed layers:** their contents are drawn straight into the parent comp (into its 3D scene for 3D layers), never as a flattened picture. That is After Effects' behaviour too, so a precomp cache cannot apply to them. Their stills, text and shapes are already reused by the layer cache.
   - **Beats:** they change every frame.
   - **Static ones:** P08's three family-tree cards. A precomp cache is meant to render each of them once for the whole span instead of once per frame. This slice checks that it does, with identical pixels.

### What is out of scope for this PR

- **Other spec items:** S3–S5 and S7–S12 come in later PRs; see the spec comments above.
- **Rows with an open fix by someone else** are not touched: #4180, #4119, #4135, #3066, #3144, #3027.


## Comment by matthewdonsemail-lab 2026-11-30T20:07:36Z
## Results: first render-speed PR (#4303: S0, S1, S2, S6)

Method: [comment above](https://github.com/storytold/effectcraft/issues/4301#issuecomment-7288987766). The PR is rebased on current `main`.

| Kinahan range (30 frames) | Before (`main`), each run | After (#4303), each run | Median |
|---|---|---|---|
| A: 10–11 s, P02 (animated 3D precomp) | 135.6, 175.1, 175.5, 170.2 s | 132.4, 143.1, 171.4 s | 172.7 → 143.1 s |
| B: 44.5–45.5 s, P08 (static card precomps) | 129.8, 102.2, 98.7 s | 100.2, 101.4, 99.0 s | 102.2 → 100.2 s |

**What this shows:**
- **Pixels:** identical in every frame of both ranges.
- **Memory:** unchanged.
- **Speed: no clear gain yet.**
  - Range A's runs overlap, because other desktop apps were using 20–35% of the CPU throughout.
  - Range B's 2% is within that noise.
  - An earlier −21% measured on an older base no longer holds: `main` has picked up other speed work since.
- **S2 works where it can.** On P08 it renders each static card once and reuses it on every later frame (2.9 reused nested comps a frame). The cards were already cheap, though.
- **Most of this project can't use S2.** Of its 113 precomp layers, 99 have Collapse Transformations on, so they are drawn into the parent comp, never as a flattened frame. 11 are animated story beats.
- **Keys are no longer the cost.** The new S0 counters show building cache keys now takes about 3 ms of a 3–6 s frame.

## What's left on this issue

1. **Find where the 3–6 s per frame goes.** Use the S0 counters plus per-layer and per-effect timings (`effectcraft-cli bench`) on Kinahan ranges A and B. This decides the order of the rest.
2. **S3:** cache each effect's output by chained hash, and skip unchanged WASM plug-in calls. Kinahan runs FilmMatch, Displacer and Chromatic on full-frame layers.
3. **S8:** build the 3D scene and shadow maps once per frame across motion-blur samples. Most Kinahan beats are Classic 3D with moving cameras and motion blur. Build on #4180, don't redo it.
4. **S5:** pool buffers and share cache hits instead of cloning them. The counters show 130–211 MB allocated per frame.
5. **S7:** keep GPU frames on the GPU, so GPU Acceleration can beat the CPU on this project.
6. **S4, S9–S12:** as specified above.
7. **Measurement:** repeat each benchmark on a quiet machine, or at least 5 times, before claiming a number.

Not reimplemented here, because others have open fixes: #4180, #4119, #4135, #3066, #3144, #3027.


## Comment by matthewdonsemail-lab 2026-11-30T20:23:12Z
## Measurement note: the test machine is biased

The before/after timings for #4303 were taken on a working desktop that was in use the whole time. Other applications took 20–35% of the CPU, and that share changed from run to run.

- The same binary on the same 30 frames ranged from **135.6 s to 175.5 s** (a 30% spread).
- That is larger than the differences being measured, so **no speed figure from this machine qualifies the PR's improvement either way**.
- **What does hold:** pixel identity (every frame byte-identical) and the work counters (keys built, nested comps rendered and reused). Neither depends on CPU load.
- **What the speed claim needs:** a quiet machine, or the full render, at the end of the PR series.

Until then, benchmark comparisons and timing runs are paused. The work continues as drafts in spec order (#4301).

## Why the P08 range did not speed up

A diagnostic on 3 frames of P08 (44.6–44.7 s) found the cause. It is not the precomp cache:

| Run | Time for 3 frames | Output |
|---|---|---|
| With the FilmMatch WASM plug-in loaded | 44.5–45.2 s | – |
| Without it | 2.9–7.8 s | **byte-identical** to with it |

- In the main comp, P08–P10 sit **above** the full-frame FilmMatch adjustment layer, and P08 covers the whole frame.
- So FilmMatch (interpreted WebAssembly over 2.07 million pixels) runs on every one of those frames, and its result is completely covered.
- That is over 85% of those frames' time, on work nobody sees.

S2 does what it should there (2.9 nested comps reused a frame), but the frame's time is elsewhere.

**Two consequences:**
- **Renderer:** skipping layers fully hidden under an opaque, normal-blended layer above them would remove this exactly. That needs its own spec item with backing; it is not in S0–S12.
- **Plug-ins:** where FilmMatch is visible (P01–P07), it is probably still the largest single cost per frame. That is the WASM runtime (S11), with the compiled-runtime work in #4119.


## Comment by matthewdonsemail-lab 2026-11-30T21:08:26Z
## Progress: draft PRs so far (stacked, in order)

| PR | Spec item | What it does |
|---|---|---|
| #4303 | S0, S1, S2, S6 | Work counters; 128-bit memoised layer keys; precomp cache and in-flight wait; CPU frames admitted by estimated bytes |
| #4305 | new: hidden layers | Skip layers under a full-frame opaque layer (Porter & Duff, SIGGRAPH 1984). On Kinahan, P08–P10 cover the FilmMatch layer, which ran about 13 s a frame unseen |
| #4306 | S3 | Skip a WASM plug-in call whose inputs are unchanged; run only the last effect from a kept static input |
| #4307 | S4 | Layer cache evicts by cost per byte decayed by time unused, not plain LRU |
| #4308 | S5 (part) | Copy-on-write buffers. With linear blending, every plain layer was copied each frame; it no longer is |
| #4309 | S11 (part) | Plug-in frames written to and read from WASM memory in place: one 33 MB allocation and two copies fewer per call |

**Pixels:** every PR keeps them identical. That is checked by tests comparing cached against uncached renders, and on #4303 by byte-identical Kinahan frames. **Timing:** none is claimed until the series is qualified on a quiet machine (see the measurement note above).

**Still to do:**
- **S6, rest:** register the GOP caches, WASM instances, animated images, `sampleImage`, roto and the new plug-in call memo with the memory accountant.
- **S7:** keep GPU frames on the GPU.
- **S8:** build the 3D scene once per frame across motion-blur samples, building on #4180.
- **S9:** interactive cancel and reuse across scale.
- **S10:** in-order decode requests.
- **S12:** SIMD and build flags. ROI stays with #4135.
- **S5, rest:** buffer pool; f16 storage, which needs its own pixel proof.


## Comment by matthewdonsemail-lab 2026-11-30T21:23:18Z
## Progress update

**New:** #4310 (S6, second half), stacked on #4309. It puts three more stores under the memory accountant:
- **WASM instance pool:** capped at 2 idle instances. Before, it kept one instance per concurrent call, about 100 MB each at 1080×1920, until the plug-in was unloaded.
- **Plug-in call results from S3:** registered through an adapter.
- **Decoded GOP windows:** up to 384 MB per open movie. Their bytes now count in the budget, and they halve on their next decode when the accountant asks.

**S10 read-ahead: tried and reverted.** Running read-ahead on the decode pool instead of a new thread per frame would let it decode inline on a decode thread. That skips the per-source queue that keeps a codec from deadlocking when it yields to rayon while holding its decoder lock (#4074). The plain thread stays. Read-ahead would have to go through the per-source queue (`SourceSlot::enqueue`), which needs its own look.

**Still to do:**
- **S5, rest:** buffer pool; f16 storage, which needs its own pixel proof.
- **S6, rest:** animated GIF/WebP, `sampleImage`, roto and the GPU pools under the accountant.
- **S7:** GPU frames kept on the GPU.
- **S8:** 3D scene once per frame across motion-blur samples, on top of #4180.
- **S9:** preview cancel and reuse across scale (`ui-egui`).
- **S10, rest:** in-order requests per file; one decoded entry for plain and masked use.
- **S12:** SIMD and build flags. ROI stays with #4135.


## Comment by matthewdonsemail-lab 2026-11-30T21:37:33Z
## Amendment: S8 expanded into keyed sub-items for Classic 3D

The stacked PRs showed that the cheap wins reuse work that was already cheap:
- **Collapsed precomps:** 99 of Kinahan's 113 precomp layers have Collapse Transformations on, so the precomp cache (S2) can't apply to them.
- **Classic 3D beats:** the beats are Classic 3D with a moving camera per shot, motion blur and depth of field.
- **The original S8 doesn't reach them:** it covers Advanced 3D only.

The measured production cost is Classic 3D plus the FilmMatch plug-in. S8 now reads as follows. Each sub-item is written out in full, with practice, files, dependencies, backing papers with links, and a measure, in **#4311**.

| Key | Item | Practice in one line |
|---|---|---|
| **S8.0** | Measure first | Per-frame timers splitting a 3D frame into camera, re-projection, depth of field, motion-blur samples and plug-ins; run once on one Kinahan P02 frame. They don't depend on CPU load, so this works on a busy machine |
| **S8.1** | Camera once per frame | Built on **#4180** (another contributor's open PR) as its base, not redone |
| **S8.2** | Classic 3D once per frame across samples | Layer transforms once per frame; re-project only layers that move during the shutter; running-sum accumulation (Cook et al. 1984; Haeberli & Akeley 1990) |
| **S8.3** | Depth of field | A cheaper blur than one gather blur per layer with a padded copy: over the depth-sorted scene or by depth bands (Kraus & Strengert 2007), with a pixel-identity or tolerance proof |
| **S8.4** | Keep projected cards across frames | A static layer under a moving camera re-places its cached card instead of redrawing it; the 3D counterpart of S2 for collapsed precomps (Lengyel & Snyder 1997; Shade et al. 1996) |
| **S8.5** | Adaptive samples | A layer still during the shutter gets one sample (Egan et al. 2009); a velocity-blur preview (spec P3) is labelled and preview-only, never final render (McGuire et al. 2012) |
| **S8.6** | Plug-ins in 3D beats | Points to S11 (#4309) and #4119; neither is reimplemented |
| **S8.A** | Advanced 3D | The original S8: scene and shadow maps once per frame across samples |

Work on the remaining S items is paused at a safe point until S8.0 has measured a Kinahan frame. The last stacked PR is #4310.


## Comment by matthewdonsemail-lab 2026-11-30T22:12:28Z
## Progress: stack paused

Work stopped at a safe point (see the S8 amendment above and #4311). Draft PRs added since the last update, each stacked on the one before:

| PR | Item | What it does | Known gaps |
|---|---|---|---|
| #4312 | S6, rest | Animated GIF/WebP frames, `sampleImage` buffers and roto mattes under the memory budget | GPU pools left out: they hold VRAM, which the accountant does not budget |
| #4313 | S10 | One decoded entry for a frame's plain and masked use | **One media reads test fails.** It may come from the hidden-layer skip (#4305); not yet confirmed against the stack base |
| #4314 | S8.A | Advanced 3D shadow maps built once across motion-blur samples | Now tracked as S8.A in #4311 |
| #4315 | S7 | No readback on a blank canvas; the hidden-layer skip in the GPU walker too | **GPU tests not verified:** every GPU test crashes with an access violation on the test machine |
| (branch `perf/preview-cancel-4301`, `b08ed040`, no PR yet) | S9 | A called-off preview render stops at the next layer | Render lib tests pass (494); the `ui-egui` tests were cut off when the disk filled |

**Not done, with reasons:**
- **S12 (SIMD, build flags):** explicit SIMD that is bit-exact can't be shown faster without benchmarks, which are paused on the biased machine. Changing the CPU baseline flag (`target-cpu`) is a release decision for maintainers, not a render PR.
- **S5, f16 storage:** lossy by design, so pixels change. It needs its own tolerance proof and a decision to accept non-identical output.
- **S5, buffer pool:** needs measurement against the allocator's zeroed pages. Paused.

**Next** is S8.0 in #4311, measuring one Kinahan frame. After that, the #4313 test failure and the GPU tests on a machine where they run.
