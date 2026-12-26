# VP9 holds within parallel GOPs

Native WebM export can try `EFFECTCRAFT_VP9_HOLDS=1`. It is off by default. Each admitted fixed-quality worker handles its own colour and optional alpha stream. Bitrate control keeps its history across keyframes and always encodes directly. A limited render window, refused encode credits, a zero interval or a picture larger than 4096 × 2160 samples disables the shortcut. No extra workers, reordered movie reads or different cluster boundaries are required.

## What can be replayed

For the pinned encoder at a754ce6, the inter prediction state is the visible reconstruction in LAST and the motion map. The encoder writes error-resilient inter frames without earlier motion predictors or entropy context. Equal inter bytes give equal motion maps. Equal reconstructed planes then establish that encoding the latest source left prediction state unchanged. Check all three input planes before repeating that packet. Review these assumptions when changing the encoder. The [VP9 bitstream specification](https://storage.googleapis.com/downloads.webmproject.org/docs/vp9/vp9-bitstream-specification-v0.7-20170222-draft.pdf) describes the reference and probability rules. The encoder's actual state is an additional implementation constraint.

A constant group can retain its first four packets, including the key, up to 64 KiB each. A worker can replay them when its next group starts with the same source. An edit before the stored prefix ends forces the worker to rebuild the already emitted portion and verify every byte before continuing. At most three frames are rebuilt. An edit beyond the prefix resumes at the stationary reference. The logical clock always counts emitted pictures toward the next key.

The alpha encoder makes its own decisions. CPU and GPU coverage share neutral chroma. CPU coverage may also borrow previously saved luma after an exact comparison of every alpha byte. Empty output or inconsistent key flags stop the export.

## Reading the experiment

The `effectcraft_export` debug target emits one `VP9 worker retired` line per active admitted stream, including on failure or cancellation. Sum by track. `direct + replayed` counts requested pictures processed by those workers. `direct + rebuilt` counts physical encoder submissions. `replayed_keys` is a subset of `replayed`. A replay followed by a rebuild saves no submission for that picture. Speculative work can be discarded. Neither count measures completed output or elapsed time.

Compare fresh exports with the switch off and on, using the same CPU cap, input, key interval, audio and render backend. Compare whole WebM bytes, seek and decode from every key, and check the separate coverage track. Include a final odd chroma sample change just after a key. Test constant titles and cards across many waves, demo, heavy effects, moving footage, 4K and changing alpha. The encoder produces 8-bit profile 0. A deep project exercises the existing conversion. Native 10-bit VP9 is unavailable.

No speedup is established. Reject a single byte or seek mismatch. Report paired median time by scene, geometric mean and worst slowdown. A 10× reduction in submissions alone cannot establish a 10× export speedup.
