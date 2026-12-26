# VP9 holds within parallel GOPs

Native WebM export can reuse fixed-quality VP9 pictures. Bitrate control keeps its history across keyframes and always encodes directly. A limited render window, refused encode credits, a zero interval or a picture larger than 4096 × 2160 samples disables reuse. No extra workers, reordered movie reads or different cluster boundaries are required.

## Shared pictures before conversion

Native fixed-quality WebM defaults to shared input replay when the interval is at least four and the worker passes admission. The general Tessera switch still defaults off. Explicit `EFFECTCRAFT_TESSERA=0` disables this default and `EFFECTCRAFT_VP9_SHARED=1` overrides it. For a paired baseline set `EFFECTCRAFT_VP9_SHARED=0` and leave the renderer settings identical. Disable `EFFECTCRAFT_VP9_HOLDS` and `EFFECTCRAFT_VP9_SCREEN` in both arms. Those experiments take precedence when active.

An admitted parallel RGB worker also requests certified CPU holds by default. This supplies a shared allocation across sparse scheduler passes, including one-picture passes. Unknown, edited or unretained poses still need draws. `EFFECTCRAFT_TESSERA_HOLDS=0` disables this source of sharing. To isolate codec savings, force `EFFECTCRAFT_TESSERA_HOLDS=1` in both arms. The broader GPU and serial hold experiments keep their existing defaults.

The serial path can receive the same immutable RGBA or planar picture several times. Parallel workers can receive different wrappers around the same planar picture. A [weak reference](https://doc.rust-lang.org/std/sync/struct.Weak.html#method.ptr_eq) checks allocation identity without keeping the pixel vectors alive. A [copy-on-write edit](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.make_mut) breaks the identity. Fresh allocations with equal pixels miss.

Each worker needs two consecutive equal error-resilient inter packets and matching LAST reconstructions for colour and any coverage stream. It requests encode credits only on a repeated allocation and releases the reconstruction storage after comparison. A changed allocation mid-group must appear three times before the first snapshot, so doubled footage after a cut avoids that copy. A failed comparison or refused reservation disables further probes until a new allocation or key. Each packet must fit 64 KiB.

On a hit the worker skips conversion and codec submission, copies the compressed pair and assigns fresh presentation and reference times. An edit resumes at the stationary prediction state. After any bypass the worker starts fresh encoders at the next scheduled key. Reject a single byte difference from direct encoding, including after edits. The debug message `VP9 shared input replayed_pairs` counts bypassed pictures across both streams together. A stationary 60-picture group could require just the key and two inter submissions per stream. This bound assumes the first probe succeeds.

## Byte-identical holds

For the pinned encoder at a754ce6, the inter prediction state is the visible reconstruction in LAST and the motion map. The encoder writes error-resilient inter frames without earlier motion predictors or entropy context. Equal inter bytes give equal motion maps. Equal reconstructed planes then establish that encoding the latest source left prediction state unchanged. The separate `EFFECTCRAFT_VP9_HOLDS=1` experiment compares all three input planes before repeating that packet, including across different allocations. Review these assumptions when changing the encoder. The [VP9 bitstream specification](https://storage.googleapis.com/downloads.webmproject.org/docs/vp9/vp9-bitstream-specification-v0.7-20170222-draft.pdf) describes the reference and probability rules. The encoder's actual state is an additional implementation constraint.

A constant group can retain its first four packets, including the key, up to 64 KiB each. A worker can replay them when its next group starts with the same source. An edit before the stored prefix ends forces the worker to rebuild the already emitted portion and verify every byte before continuing. At most three frames are rebuilt. An edit beyond the prefix resumes at the stationary reference. The logical clock always counts emitted pictures toward the next key.

The alpha encoder makes its own decisions. CPU and GPU coverage share neutral chroma. CPU coverage may also borrow previously saved luma after an exact comparison of every alpha byte. Empty output or inconsistent key flags stop the export.

## Lossless alpha and screen holds

Two independent experiments are off by default. Each effective policy gets a separate retained-output cache identity.

* `EFFECTCRAFT_VP9_LOSSLESS_ALPHA=1` sets the auxiliary VP9 encoder of an RGBA export to quality 100 with no bitrate target. The 8-bit coverage samples occupy luma, with neutral chroma. The colour controller keeps its settings. Alpha bytes are outside its target and can make size estimates optimistic. Alpha-only greyscale output has no auxiliary stream.
* `EFFECTCRAFT_VP9_SCREEN=1` lets a native worker display an exact match to the previous reconstruction using VP9 `show_existing_frame`. This applies separately to each stream already at quality 100 without a bitrate target, with at least two pictures per key interval. It can accelerate a stationary matte over moving lossy colour. The colour comparison is after 8-bit 4:2:0 conversion, so RGB detail lost during conversion stays lost.

Screen mode takes precedence over byte-identical holds on eligible streams. It requires the same render window, area and memory admission. Under pressure the encoder can submit every picture directly, preserving the requested alpha quality. A worker always submits a new key at the scheduled boundary. Between keys it can display slot zero only after a recognised refresh with zero quantizer and loop filter and a complete match of all three visible planes. A display packet leaves references intact. An edit resumes encoding from the last submitted picture. The muxer still writes each timed sample and its optional [alpha addition](https://www.matroska.org/technical/block_additional_mappings.html) on the original clock.

## Reading the experiments

The `effectcraft_export` debug target emits one `VP9 worker retired` line per active admitted stream, including on failure or cancellation. Sum by track. `direct + replayed` counts requested pictures processed by those workers. `direct + rebuilt` counts physical encoder submissions. `replayed_keys` is a subset of `replayed`. A replay followed by a rebuild saves no submission for that picture. Speculative work can be discarded. Neither count measures completed output or elapsed time.

Compare fresh exports with one switch changed at a time, using the same CPU cap, input, key interval, audio and render backend. Seek and decode from every key as well as continuously. Include a final odd chroma sample change just after a key. Test constant titles and cards across many waves, demo, heavy effects, moving footage, 4K and changing alpha. The encoder produces 8-bit profile 0. A deep project exercises the existing conversion. Native 10-bit VP9 is unavailable.

For byte-identical holds reject any WebM byte difference. For lossless alpha require unchanged colour packets and exact decoded coverage against the source. For screen mode expect different bytes. Compare every decoded plane with the direct lossless baseline, including on an independent decoder. Reject any timestamp, key, seek or decoded sample mismatch. Check reported `screen=true` workers separately from workers using byte-identical holds.

An admitted stream with 60 identical pictures in one 60-picture GOP could use one encoder submission and 59 display packets. Reconstruction copies, comparisons, rendering and writing still cost time. Report paired median time by scene, geometric mean and worst slowdown. No speedup or independent decoder compatibility has been measured.

## Moving loops in one export

Set `EFFECTCRAFT_SPLICE_REPLAY=1` for the native first-export experiment. Use the same job with the variable off as the baseline. No disk cache is required. A job with a disk cache attached keeps its existing replay path. In both arms enable `EFFECTCRAFT_TESSERA_HOLDS=1` for the broader CPU picture proof, including eligible generated RGB artwork with an independent soundtrack. The simpler moving-solid proof can also admit RGBA without this setting.

Each complete output group must match an earlier fresh group at **every** sampled position. The planner checks at most 4096 pictures with an interval of at most 256. A group whose first and last samples match can still contain an edit. In `A A B A B`, for example, the source for the final B is the third output group even when the second A was too large to retain. The dictionary converts fresh offsets to output positions before capture. It reserves up to 16 MiB per job within the cache budget and stores only referenced groups. Refused sources are encoded normally. The last replay of a source transfers its payloads to the mux window.

Only fixed-quality CPU jobs with strict footage checks, full-size output, supported picture proofs and an unrestricted render window qualify. Screen mode, external sinks and staged timelines decline. Both serial lookahead and parallel dispatch stop before a replay. An incomplete group, including a short final tail, is never used as a source. Each colour and optional matte packet must agree with the closed key grid. The muxer assigns times from the destination frame index and [Matroska timestamp scale](https://www.rfc-editor.org/rfc/rfc9559.html#section-11). Opus remains continuous and advances on the original cluster boundaries.

Compare complete WebM bytes including the audio tail. Inspect `packet_replay.planned_frames`, `muxed_frames` and `first_miss`. Written counts advance only after successful cluster output. Disk reuse counters exclude these pictures. Twelve complete copies of a single moving GOP could need one rendered and encoded group. This assumes full admission and exact period alignment. It gives no measured wall-time result.
