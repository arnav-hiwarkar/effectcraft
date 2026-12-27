# TESSERA export development snapshot

This branch combines work for evaluation. Fork CI and the export regression workflow report on specific revisions. Match their head SHAs to the build before interpreting any result. The performance goals remain 10× for first exports, 50× for unchanged and revised exports, and half the peak resident memory. Measure all three separately.

## Encoder provenance

The default CLI uses stock `craft-video`. The [optional offline build](patches/README-10wh.md#compare-stock-and-patched-encoders)
records the exact base patch, application revision and executable digest.
Historical wavefront measurements apply only to their original configurations.
Keep stock versus stock and stock versus patched comparisons separate.
The fork regression workflow's manual `compare_codec` option adds an independent
five-pair screen in `report/codec`. It validates the same-head build receipt and
reruns the full corpus on one runner. A changed decode still triggers the usual
hold for separate quality evaluation.

## Editing a software AVC movie

Enable `EFFECTCRAFT_TESSERA_REVISION_INPUTS=1` on both the seed and edited
export with a persistent cache. This experiment stores verified 8-bit CPU
4:2:0 pictures for eligible generated scenes. A changed movie starts a fresh
encoder at frame zero. The label `cached inputs re-encoded` counts pictures
that skipped drawing and conversion. Only packet replay counts toward
`reused_frames`. The umbrella TESSERA switch also enables this feature. Set
the individual switch to zero to isolate other reuse paths.

This can increase disk writes. It declines external footage, nested sources,
high bit depth, hardware and parallel GOP encoding. Compare a cold export,
unchanged repeat, two-frame edit and undo against a fresh export of each
version. A source change or cache purge must never publish a stale movie.
Timing and peak memory for the integrated path remain unmeasured.

## Trying the engine

Set `EFFECTCRAFT_TESSERA=1` for a native export to enable the [exact reuse paths](docs/tessera/switch.md).
Use a fresh disk cache for each cold comparison. For constant quality HEVC, AV1 or VP9,
try an animation repeated at whole closed-group boundaries, then repeat the comparison
with a one-frame shift and continuously changing footage. Look for `repeated groups planned`
and `loaded` in the encoder label. A high hit count alone cannot establish a wall-time win.
To isolate this path, use only `EFFECTCRAFT_TESSERA_REPEATS=1`. Bitrate histories, H.264,
ProRes and unkeyable scenes provide negative controls. Measure quality, size, audio sync,
frame count, seekability, decode time and peak memory independently.

## Where this revision can avoid work

| Regime | Work avoided | Limits to measure |
| --- | --- | --- |
| [Covered CPU solids](docs/tessera/graph.md) | A full opaque cover can suppress entire static blur layers. | Partial coverage, effects with external reads, animation and read tracking decline the shortcut. |
| Stepped affine shutter | Consecutive bit-identical transforms share a resample. Every original weighted addition still runs in order. | Twenty samples at two consecutive poses need two resamples. Continuous motion can still need all twenty. |
| Transparent precompositions | Trim clear margins before eligible CPU effects and Echo. | Rotation can change the adaptive sample count. Check blur rounding, seams and peak resident memory. |
| [HEVC holds](docs/tessera/hevc-stills.md) and [raw movie holds](docs/tessera/raw-mov-holds.md) | Reuse certified samples or opt into variable durations where supported. | Verify each presentation time, player seeks and audio. Keep constant-rate output for fixed-count consumers. |
| [Streaming and sparse retries](docs/tessera/proc-io.md) | Offer early MP4 fragments and skip byte-identical replacement ranges on eligible Linux MOV retries. | The receiver must verify the acknowledged prefix. Replacement still needs the locked original and its recovery journal. |

These are development paths. No speedup, quality parity or memory ratio
has been established for this integrated revision. Source tests cover both
acceptance and refusal conditions. The paired export matrix remains open.

## Verifying a revision

Run the fork CI workflow on `10wh/all`. A push to that branch also starts
the [export comparison](.github/workflows/export-bench-gate.yml). It builds
the historical reference and candidate, then alternates five cold CPU
pairs per scene on one runner. The reference at `a7e813c8e` needs two
recorded build corrections for the helper workspace and worker callback.
The candidate must build from its committed sources.

The report separates the original 15 scenes from the full 20 scenes, including motion, 4K, alpha, Main10 and
odd dimensions. Inspect the manifest, decoded outputs, per-scene medians,
geometric mean and worst regression together. A partial run cannot
establish a combined gain. The cold comparison does not establish deep
source precision, device quality, or warm revision performance.

With `EFFECTCRAFT_GOP_HOLDS=1` eligible generated artwork can now share
a returning pose across nonadjacent requests in one parallel CPU batch.
A request with an unknown picture key keeps its own render slot. Kept
exports copy the representative frame's read log to every duplicate.
The encoder still receives every frame in order. Reject this optimization
on any plane mismatch, missing source record or sustained dense slowdown.

## Choosing a path on the integrated branch

These are development switches. The timing receipt and the final job status
tell you which work was actually performed. All speed, memory and quality
predictions below are unmeasured. The ordinary job runs without a daemon.

| Workload | How to select it | Expected benefit and principal risk |
| --- | --- | --- |
| Repeated animation in a first export | Set `EFFECTCRAFT_SPLICE_REPLAY=1` and `EFFECTCRAFT_TESSERA_HOLDS=1` for [full closed HEVC groups](docs/tessera/m5-loop.md). Use strict CPU render, Main 8-bit constant quality, no disk history or external encoder. | Highest potential for a looping card. Matching pictures can skip rendering, conversion and encoding. One changed interior picture, failed proof or invalid packet must prevent that replay. Audio follows destination time. |
| An edited bitrate movie | Use `EFFECTCRAFT_TESSERA_EVEN_GROUPS=1` on both exports with a dedicated disk cache for [H.264 or AV1 MP4](docs/tessera/opus-repeat.md). | Unchanged groups can survive an edit. Quiet and busy shots lose the ability to trade bits. Compare against a fresh export under the same policy and separately against continuous rate control. |
| Returning poses or repeated masks | Enable [exact picture holds](docs/tessera/m5-holds.md) with `EFFECTCRAFT_TESSERA_HOLDS=1`. [Static adjustment coverage](docs/tessera/m5-licm.md) can persist within a CPU job. | Separate render savings from encoder time. Pose equivalence covers only supported generated artwork. Matte retention competes with other caches. |
| Uneven closed groups | [Available encoder dispatch](docs/tessera/m5-segments.md) uses `EFFECTCRAFT_GOP_SHARDS=1`. | Reassign work when an encoder finishes. Ordered mux can still block on a slow first group. |
| Device packing | On native headless devices, [request direct mapping](docs/tessera/m5-leases.md) with `EFFECTCRAFT_GPU_DIRECT_MAP=1`. | A supporting adapter can omit the explicit staging copy. Eligible half-size hardware jobs use [mapped borrowing](docs/tessera/astra20-zerocopy.md) after a packing probe. Disable with `EFFECTCRAFT_GPU_SURFACE_LEASE=0`. The helper still uses file transport. Discrete GPUs may regress. |
| Hardware input | A matching provider advertises [surface layouts](docs/tessera/m5-transport.md). The [CPU sink](docs/tessera/m5-binding.md) can write NV12 or P010LE directly from a resolved canvas. | [VideoToolbox](docs/tessera/m5-vtsurface.md) can read straight into pitched planes. [Linux and Windows](docs/tessera/m5-vendor.md) can avoid UV interleaving. File transport remains. |
| Operator-installed encoders | On Linux select [SVT-AV1, libaom or Kvazaar](docs/tessera/opus-software.md) explicitly with `--video-helper`. | Limited to supported 8-bit MP4 bitrate requests. Operator supplies the executable and handles licensing. Unsupported trials can decline before submission. |

## What the integrated paths can avoid

1. **Repeated animation.** On the strict CPU path, a moving intro and a brief interruption need not invalidate later exact matches. The [picture proof](docs/tessera/m5-loop.md) compares up to eight recently encoded groups together. It handles a narrow subset of generated solids, fixed shapes and plain bundled text. An independent audio-only layer may continue on the destination clock. If four complete groups repeat twenty times, four encodes could serve eighty groups. The theoretical saving is 76 group encodes. Packet storage, proof time, audio, muxing and publication still cost time. No wall-clock factor follows from the count.
2. **Partial motion.** Add `EFFECTCRAFT_TESSERA_CARD_HOLDS=1` to the holds switch for the [CPU card path](docs/tessera/astra20-hold-elision.md). It redraws the union of old and new bounds. Broad changes revert to full frames. [Encoder priors](docs/tessera/hint-oracle.md) can avoid repeated widening of an identical retained allocation. The experimental HEVC search change is a separate unapplied patch.
3. **Multiple deliveries.** With `EFFECTCRAFT_AV1_FANOUT=1`, a native headless queue can [feed adjacent AV1 WebMs](docs/tessera/astra20-fanout.md) from one software AV1 MP4 leader. Keep identical video settings and stable sources. Each output pays for audio and writing. Staging a follower does not publish it. In the ideal two-output case the saving is at most one video pass.
4. **Concurrent audio.** With `EFFECTCRAFT_PARALLEL_AAC=1` a native multicore job can lend the same AAC encoder to a worker for one bounded mix at a time. Drain before a subsequent mux write, including replay. One priming interval and one final flush cover the movie. Compare sample positions and decoded endpoints against serial output.

5. **An unchanged imported intermediate.** The library's `ProResIntermediate::render` captures a bounded video-only MOV. After import, use its `export` method on a strict, unmodified single-layer composition with the same project and output settings. Only eligible RGB 4:2:2 files qualify. The provider must confirm the bytes and interpretation. A miss takes the usual encode path. A late source change fails staging. Count the initial encode, retained MOV, source comparisons and destination write separately.
6. **Different AV1 bitrates or resolutions.** Set `EFFECTCRAFT_AV1_LADDER=1` for compatible adjacent bitrate-controlled WebM modules. Keep the leader unscaled. Each smaller rendition takes its own resize from the same cropped source and encodes its own continuous stream. This can eliminate repeated drawing. It still pays for each video encoder.

## Device and memory boundaries

- Eligible leased RGB surfaces filter the premultiplied image while packing NV12 or P010 after a CPU parity probe. Automatic borrowing requires exact 2× reduction on both axes, width divisible by eight and even height. Other ratios require both `EFFECTCRAFT_GPU_SURFACE_LEASE=1` and `EFFECTCRAFT_GPU_FUSED_RESIZE=1`. Separate planes default to exact 2× reductions on both axes with even output dimensions after a packing probe. Use `EFFECTCRAFT_GPU_PLANAR_RESIZE=0` to disable them or `1` for other supported sizes. Bilinear and bicubic use separate kernels. Reductions beyond two to one on either axis, a nonempty crop, padded input textures or codec padding fall back to ordinary output filtering. Traffic accounting uses output pixels and includes logical filter taps. Compare values against CPU resizing before claiming parity.
- [VideoToolbox input pooling](docs/tessera/proc-vt-intent.md) accepts `EFFECTCRAFT_VT_ASYNC_DEPTH` from 1 to 8 in the isolated helper. Input buffers have IOSurface backing on this route. Sharing a GPU handle with the app remains unsupported. A rate receipt cannot establish perceptual quality.
- [Fixed HEVC QP](docs/tessera/astra20-cqp-roi.md) requires matching IDR, predicted and forced-IDR samples. Leave the provider rate override unset and disable B pictures. The [reordered provider experiment](docs/tessera/bframes.md) instead requires VBR and a live B picture. No native ROI map is implied by either trial.
- The decoder uses an operator-installed executable selected with `EFFECTCRAFT_HW_FFMPEG`. Linux and Windows permit `EFFECTCRAFT_HW_PREFETCH=1` for a single speculative forward batch. macOS retains its serial VideoToolbox download. Windows selects `EFFECTCRAFT_HW_DECODE=d3d11va`. Downloaded frames still occupy host memory.
- The [shared Linux AV1 sidecar](docs/tessera/astra20-svt.md) targets SVT 4.0.0 with a pinned executable and two shared input slots. The operator supplies the program and resolves redistribution terms. Measure child processes separately.
- The [Linux allocator experiment](docs/tessera/mimalloc-guard.md) uses a separate executable. The cooperative guard allows 20% above an operator-supplied baseline and can overshoot between samples. It neither halves memory by construction nor counts helper or GPU allocations. A late refusal may leave a completed output.

## Reading the receipts

Read `rendered[].timing.encoder` or the queue's `last_timing.encoder` for
planned and muxed in-movie replays or provider input layouts. Only
`reused_frames` counts persistent encoded hits. A planned replay can fall
back. A completed mux write still requires final publication. Input bytes
describe payload size, excluding driver, file and staging traffic. There
is no dedicated interactive forecast or cross-process GPU import here.

[Hardware-decoded pictures](docs/tessera/opus-keys.md) stay out of software
disk entries. File identity still uses size and modification time. A
replacement preserving both can escape detection. Keep original media
outside the managed cache directory. Neither the revised rate policy nor
decoder isolation demonstrates a general solution to stale sources.

For later evaluation, compare paired exports on a single runner for demo,
titles, cards, moving graphics, footage, heavy effects, 4K, alpha, deep
colour and odd dimensions. Report every class, geometric mean, worst case,
decode and peak memory separately. Include a hidden one-frame change,
nonrepeating sound, cancellation and a cold start. Reject on stale output,
incorrect seek, timing or precision loss. A hardware comparison needs both
quality and size. Time paid by speculative preparation counts toward work.

## Hardware and media integration, 27 December IST

The source now includes an explicit route from deep composition through 10-bit
planar conversion and a file-backed hardware exchange. To try that route on a
Mac with a separately installed compatible helper and a deep RGB project, use

```sh
effectcraft-cli render --project example.ecproj --comp Main --format hevc --profile main10 --rate-control quality --video-quality 70 --video-helper vt-intent=/absolute/path/to/helper --out trial.mp4 --json
```

Inspect the encoder receipt. A provider can decline before submission and
the software encoder can complete the movie. A failure during submission,
drain or the final byte comparison aborts publication. The quality anchors
are hypotheses. The five percent tolerance applies to video bytes only.
A simple title can fail the guard despite looking good. Neither a successful
probe nor a size match establishes image quality or physical acceleration.

| Surface | Included in development source | Limits |
| --- | --- | --- |
| [Rate intent](docs/tessera/full-intent.md) | Explicit `-intent` providers, HEVC quality mapping by cadence, pixels and depth, H.264 bitrate preservation, receipt and size guards | Uncalibrated. Native CQP, cross-provider CRF equivalence and per-picture ROI remain open. |
| [VideoToolbox](docs/tessera/full-vt10.md) | H.264 High, HEVC Main and Main10, NV12 and P010, trial encode, property confirmation and final drain | No B frames in this route. Requires a Mac trial. |
| [Linux](docs/tessera/full-linux10.md) and [Windows](docs/tessera/full-windows.md) | NVENC, AMF and QSV on both, VAAPI on Linux. Operator-supplied hardware encoder with CBR or VBR request and live forced IDR probe | No independent driver rate readback. Windows uses vendor APIs through the installed executable. Operators own executable trust and licensing. |
| [Deep GPU path](docs/tessera/full-gpu10.md) and [exchange](docs/tessera/full-exchange.md) | Float RGB to limited Main10, ordered steady-state maps, host depth validation, original deep fallback and planar submission | Host readback, file transfer and provider packing remain. No external texture import. Persistent encoded cache jobs retain CPU deep packing. |
| [Hardware decode](docs/tessera/full-decode.md) | Opt-in Linux VAAPI or CUDA and macOS VideoToolbox, bounded batches from an IDR, independent software cursor | Restricted AVC and HEVC MP4 only. Mac preroll stays on surfaces inside the decoder. Kept frames cross a CPU pipe. Reordered or edited video and ambiguous colour stay on software. |
| [Queues](docs/tessera/full-fanout.md) and [spool](docs/tessera/full-splice.md) | Adjacent eligible deliveries share video under `EFFECTCRAFT_FANOUT=1`. Each delivery owns sound, mux and publication. Independent MP4 groups can spill to private disk storage | Continuous rate history remains indivisible. Spill requires Unix free-space reporting. `EFFECTCRAFT_QUEUE_BLUR_REUSE=1` is restricted to confirmed CPU layer output. Viewer pixels stay separate. |
| [Audio timing](docs/tessera/full-sound.md) | AAC preflight, priming edits and preroll. WebM VP9 and AV1 drain Opus and discard tail samples. Long clusters split before relative timestamps overflow | Player interoperability and exact endpoint behavior remain unverified. |

## Development integration

The fork branch `10wh/all` carries development source. The 26 December baseline for this wave is `cf5ad2510`. Earlier measurements in EXPORT-EVIDENCE.md and EXPORT-HOURLY.md belong to the revisions identified there. This wave has no build, test, speed or memory evidence.

The [immutable output plan](docs/tessera/plan.md) now drives real writer selection and progress for the existing entry points. Rust callers can use `effectcraft_export::plan::ExportPlan::compile(&job)` to inspect the requested and coded geometry, render and storage depth, rate, span and field sample at an index. Call `plan.require(requirements)?` before submitting that job to refuse codec rounding, missing continuous alpha or insufficient stored bits when the caller explicitly requires them. These are output constraints. An encoder or hardware provider can still decline the request at open.

The planner is deliberately split by when each fact becomes available. The timeline resolves first. The stream planner derives ordered groups from codec configuration and content keys. Cache entries must validate on read. Each miss can still use cached composition work, partial conversion or the full renderer. The muxer owns final track timing, and a successful writer still has to publish. Direct source-file packet copying, a universal zero-copy hardware bridge, a unified preview cache and a provider-independent quality guarantee remain open.

## Running the development paths

Use the standard headless render command. Give the CLI a dedicated cache directory for persistent reuse. The disk cache has eviction and replacement policies. Keep source media and deliverables outside that directory.

```sh
effectcraft-cli render --project example.ecproj --comp Main --format h264 --disk-cache ./export-cache --out first.mp4 --json
effectcraft-cli render --project example.ecproj --comp Main --format h264 --disk-cache ./export-cache --out repeat.mp4 --json
```

Inspect `rendered[].timing.reused_frames` alongside the frame count and external elapsed time. A file in the cache does not guarantee a hit. A frame can be counted as reused before the muxer finishes, so only count successful exports. The optional `EFFECTCRAFT_SHORT_CACHE=1` experiment shortens the protection for reused layers in a single-output export. The normal policy remains active for shared and multi-output caches. A remembered eviction miss restores the longer protection. Earlier release can cost more when layers recur.

## Execution and correctness boundaries

1. The queue snapshots the project, settings and output modules. The guarded native worker signals completion to the CLI. Timeouts still permit progress updates. The final poll joins the worker and applies all outcomes, including delayed failures.
2. The export computes source-dependent frame keys for eligible persistent caches. Missing keys, unknown dependencies or failed entry validation require fresh work. The output path is independent of image identity. Video and audio have separate clocks. Audio is still mixed and muxed for a video cache hit.
3. Sequences and ProRes can reuse single images. Independent constant-quality groups are reusable after edits. In the explicit group API, the H.264 planner looks for actual cuts and preserves the longest complete match. Each renderer has a finite search budget. Exhaustion turns the remaining uncovered suffix into fresh work. Fixed intervals and independent images bypass this search budget.
4. Each new packet is borrowed from the mux path until the pending cache group admits it. The write path counts paired VP9 colour and alpha as one frame. Sequence payloads are copied after deduplication and byte reservation. On WebM replay, clusters take ownership of payloads in order. The next group cannot discard data still needed by a later batch of the current group.
5. Entry validation, cancellation, staging, encoder flush, track finalization and destination publication remain required. An unsuccessful export must not replace a usable previous file.

**Rate-control policy.** A keyframe can reset picture references while previous frames still affect the bitrate controller. For example, caching a black-to-white cut and then its reverse can cover an all-black movie with two groups even though a fresh encode would have no cut. A complete set of group hits fails to establish one history.

The render queue and CLI use `export_continuous_async`. All H.264 presets and the bitrate modes of HEVC, AV1 and VP9 require a single video entry keyed by every ordered frame and exact length. An edit to a picture, a missing dependency or any invalid read forces a fresh continuous encode. A previous complete movie can still supply its video for an unchanged or audio-only export. The existing explicit library entry points with `JobOptions::kept` allow group reuse across rate histories. That option can change size and quality on edits. The two policies use distinct keys for rated video.

One history is limited to 65,536 packets including paired alpha and the storage limits below. At a hypothetical 10 Mb/s, 64 MiB holds about 54 seconds. Longer video can miss entirely. The writer merges source logs into a bounded union as the encoder drains, keeps interior sync markers and records H.264 timing relative to the start of the movie. On a miss it does not restart rate control at cache boundaries. The stored unit covers the drained video stream, independent of later audio or destination publication success. As with other cache entries, source stamps are checked at use. This does not lock source files against concurrent edits.

For a single H.264 picture the mux path now compensates for the track edit even when no second timestamp reaches the encoder. The cache identity excludes older affected singletons. Decode and seek evidence is still pending. No claim of continuous-encode equivalence is made.

## Packet storage and read scheduling

The four export paths derive an immutable stream plan from the actual output settings. The plan records packet multiplicity, group boundaries, timeline placement and duration. It defers the initial encoder description until cache eligibility is known. The muxer still obtains the final track description independently.

The native encoded cache writer checks the complete file size before staging and requests at most 64 KiB of scratch space. The file layout is unchanged. The writer sends large packets directly to an exclusive temporary file, includes each header and payload byte in the existing checksum once, then appends the checksum. A failure to reserve scratch, write, flush or match the planned length prevents publication. The original cache entry remains available if replacement fails.

For D bytes in N packets and F bytes of source records including the count, the file contains D + 13N + F + 36 bytes. A 64 MiB payload with 65,536 packets and no sources previously requested a separate 67,960,872-byte buffer. The smaller scratch reservation avoids this allocation. The queue and active writer still own packet data. A write in progress can overlap new queued work. The file size and required free disk space stay the same. Peak RSS and throughput have not been measured.

The export reader takes one bounded handle and fills the final packet buffers directly while checking the file. A buffered prefix holds the dependency list and may include some of the first packets. Those bytes enter the checksum once. The reader requires an exact footer and EOF before exposing the unit. It still budgets twice the indexed file length plus packet descriptors for each occurrence, leaving room for source-list parsing. It schedules up to 128 MiB at once and lets one larger request proceed alone. A sealed entry above 96 MiB or a group above 64 MiB of payload becomes a miss. The reader checks the opened file, exact packet count, key, source stamps, first sync flag, payload length and checksum. A replacement that exceeds its reservation also becomes a miss.

The budget applies per refill. Header preflight, source lists, allocator overhead, concurrent exports and other application allocations can raise RSS above it. None of these limits changes the disk format or authorizes deletion on a failed read.

## Repeated ProRes pictures within a batch

On a native 8 bpc ProRes export with strict footage and multiple Rayon workers, two different sample times can produce the same final RGBA bytes in separate allocations. The exporter first checks shared allocation identity. For distinct allocations in the same batch it compares all the final bytes, including alpha, before sharing a compression. The ProRes encoder at the pinned revision uses a fixed configuration, ignores the frame index and returns one independent sample with no composition offset. Each presentation still passes through the normal packet writer with its own source records. Audio, frame count and the parallel encode window stay in place. The previous batch's packet can continue only through the actual last allocation by pointer identity.

For buffers of at least 512 bytes, five 64-byte probes can reject a mismatch early. A difference outside those probes still fails the full comparison. After such a miss the exporter skips the next seven distinct comparisons, even across batch boundaries. This bounds repeated expensive misses at the cost of some missed reuse. Full equality reads up to 8,294,400 bytes per side at 1920×1080 and 33,177,600 at 3840×2160. No extra raw frame is retained for comparison.

For example, at exactly 30 input pictures per second sampled at 60 without interpolation, an aligned batch of four can contain A A B B. With separate allocations this needs two compressions instead of four. Shifting the start by one output sample gives A B B C and three compressions. At a batch size of one there is no new saving. These are conditional work counts. Existing held pictures may already share allocations, and compression can overlap rendering.

Measure fresh exports with repeated and changing footage, shifted spans, fractional rates, single-pixel changes near the end of the buffer and moving overlays. Compare actual compressions, complete MOV bytes, timeline and PCM against fresh independent encodes for 4:2:2 and 4:4:4:4. Include deep renders and raw MOV as controls. The disk reuse counter does not measure this optimization. No timing, memory or correctness result is available for this change.

## Additional first-export paths

| Change | Eligible work | Cost or risk |
|---|---|---|
| PNG carry, `7494b33ba` | Known holds across one-frame batches on strict native disk output without persistent or byte reuse. A successful first-frame seed can serve the entire hold. | Up to 12 MiB of charged compressed storage. Later holds wait for repetition. Every destination still needs a write. |
| ProRes, `2529b6912` | Equal adjacent packed RGBA8 pictures in one multicore batch. | Full byte comparisons after cheap rejects. Backoff can miss repeats. |
| [Sparse conversion](docs/sparse-convert.md), `98aad6fc2` | Aligned 8-bit chroma cells go directly into the copied destination planes. | Copying the old picture remains. Odd boundaries and other code modes take the existing conversion. |
| [Deep HEVC](docs/deep-sink.md), `aa3431e17` | Share the immutable Main10 packing result with the CPU GOP cache. | A distinct 1080p picture has 6,220,800 bytes of planar samples. This is a potential copy saving per admission. Sharing itself adds bookkeeping. |
| [Packed GPU readback](docs/parallel-gop-readback.md), `4b6e38383` | Eligible parallel exports and their GPU probes request packed pictures by default. Set `EFFECTCRAFT_GPU_GOP_PLANES=0` to opt out. | Excludes persistent reuse, deferred devices and selected CPU jobs. Confirm real multi-worker admission, fallback, range, precision and device loss before relying on it. |

The [streaming WebM muxer](WEBM-STREAM.md) from `7462e94cd` sizes each cluster before writing borrowed video, auxiliary alpha and audio bytes. Cluster payload staging is avoided at the cost of more writes. The destination must still propagate failures from any write and the final Segment size patch.

The CPU compositor can collapse a coincident stack of opaque, plain solids to its covering layer (`80f2c75c6`). This applies to blank strict export canvases with matching integer translations and extents at full resolution. The guard excludes mixed sources, effects, persistent stores, profiling, nonstandard colour processing and more than 64 layers. The decision is local to one sample. Revealing a skipped solid later can cost a cold draw.

These changes have no integrated runtime evidence. The bounded reader comes from `00c6374a7`. The sealed writer limit and the continuous-rate host policy come from `1144cf2d8` and `f2bcb78c9`. Neither a changed cache policy nor a lower allocation count establishes a wall-time or peak-memory win.

## What would establish a result

Use fresh processes and alternate baseline and candidate order on the same runner. Record the exact app, patch, resolved codec, hardware, input and output identities. Keep the cache empty for cold runs. Include cache setup, flush, close and publication in elapsed time. Compare each revision with a fresh export of the revised project. Record actual reused frames and input changes. Measure plain repeats, localized edits straddling a group boundary and audio-only edits separately.

Cover the intro, titles, cards, moving layers, nested grid, footage with audio, procedural noise, 3D, mattes, motion blur, moving and card scenes at 4K, partial alpha, high precision and odd dimensions. Publish per-scene paired medians, geometric mean and worst regression for both wall time and RSS. Preserve failed and refused rows. Exercise constrained memory, eviction, corrupted entries, disk full, slow sinks, cancellation and a killed worker.

Require independent native-depth decoding, exact frame and packet timelines, clean seeks including the last group, audio span and continuity, geometry, range, matrix, transfer, precision and alpha. When output changes, compare quality and size across a rate ladder as well as worst frames. No single-scene result establishes a general gain.

## Provenance

Development inputs include repeat-cache commit `6e7cde2c5`, CLI wake `560cac27c`, optional layer retention `1c0836b3a`, packet transfers `263495e74` and `bc6c254c3`, and bounded search `d80f18413`. Later inputs are stream planning `11fbbfa90`, read admission `f9a99a147` and `e4b6a06f3`, direct cache writing `df9ffee2d` and single-picture timing `f49c34234`. The optional encoder patch is described in [the patch notes](patches/README-10wh.md). A normal checkout does not apply it automatically. The optional hardware paths below have separate build and distribution requirements.

## Opt-in spill for a single large MP4 history

The native library entry point `export_continuous_spill_async` can capture a complete privately staged MP4 video after it crosses 64 MiB. Existing APIs retain their limits. Only rated H.264, HEVC and AV1 streams with one sample per frame qualify. The [companion reader](docs/history-replay.md) verifies the entire history on one handle before replay. It checks each packet again before muxing. A late read error or purge invalidates the staged attempt. No throughput or peak memory gain has been measured.

The producer moves the prefix to an unnamed file once and appends the remaining mux samples directly. A purge, missing dependency, absent sync at the start, incomplete drain, insufficient space or I/O failure retires the optional capture. A finished video can be cached independently of later audio or output publication. The full history key, record layout and checksums are unchanged. The writer verifies the private record checksum and exact EOF while copying into the exclusive stage with at most two 64 KiB buffers. No private path is reopened or deleted by name.

One cache instance admits one such capture through queueing and publication. The sealed file must fit in a quarter of the effective cache, up to 1 GiB, with at most 65,536 packets, 64 MiB per packet, and 1 MiB of serialized source records. The producer leaves room for the existing entries, private file, cache stage, disk reserve and outstanding same-volume recovery copy. It checks current volume space at each new growth allowance and again before and after staging. Unknown space, including on platforms without the Unix volume query, disables spill. These samples cannot lock out concurrent writes or guarantee space for future output.

For 750,000,000 bytes in 18,000 video packets and no dependencies, private records occupy 750,234,000 bytes. The cache stage adds 750,234,040 alongside them. Including the reread, capture and publication transfer 2,250,702,040 extra logical bytes. The original 64 MiB prefix can remain live until migration starts. Disk traffic, cancellation latency, cache flush time and actual resident memory need paired measurements.


## Experiments integrated with spill and hardware

- [Hardware media engine](docs/hardware-media-engine.md) and [VT rate policy](docs/vt-rate.md). The explicit native exporter can request H.264 or HEVC through an isolated helper. It excludes packet caching and parallel GOP restarts. Actual device acceptance, codec headers, quality at matched size, helper licensing and distribution remain unverified. The Linux bridge supports explicit H.264 provider trials. No helper binary is bundled or selected by default.
- [Shared lookahead](docs/gop-lookahead-budget.md) coordinates optional GOP work across participating jobs. Required frames proceed independently. The shared queue watermark does not include render surfaces.
- [Conversion reuse](docs/export-prior-probe.md) can verify consecutive RGBA row pairs before reusing their converted samples. With the probe disabled the aligned sparse converter stays available.
- The isolated draw port from `24051ad73` indexes potential shadow casters by light direction. Its earlier lit-scene measurements came from a different branch. Other scenes and peak memory remain open.

## How much repeat time can the host spend?

[Run 51949790830](EXPORT-EVIDENCE.md) includes five paired process times and inner export times for each of 15 scenes. These are older binaries. In each pair, divide the original baseline process time by 50, then subtract the unchanged repeat’s own internal wall time. That leaves the total allowance for all other work, including process startup, cache setup outside the timer, polling and shutdown. This calculation holds the measured baseline and inner times fixed. It predicts neither the next baseline nor the effect of the completion wake.

| Scene | Median inner repeat ms | Median remaining allowance for 50×, ms |
|---|---:|---:|
| demo | 22.12 | 139.03 |
| title | 7.68 | 46.80 |
| cards | 7.07 | 25.47 |
| moving | 10.61 | 50.38 |
| grid | 14.27 | 152.95 |
| footage | 43.11 | 36.15 |
| fractal | 6.88 | 306.50 |
| three | 7.68 | 353.41 |
| mattes | 7.57 | 107.75 |
| mblur | 9.31 | 180.41 |
| moving4k | 5.90 | 85.23 |
| cards4k | 5.09 | 35.62 |
| alpha | 5.22 | 1.02 |
| deep | 2.70 | 64.04 |
| odd | 8.30 | 46.56 |

Alpha leaves just 1.02 ms at the median. Even instantaneous completion notification cannot guarantee that budget. Measure the change with both baseline and candidate using the same host wake policy, and separate cold startup from cache and publication. Count changed pictures and rate history for revisions separately.

## Memory and render reuse under parallel encoding

The HEVC retention change (`1670ac2fe`) skips the local copy of a GOP for a worker that cannot consume it. Its proof depends on round-robin ownership, aligned start, a matching key interval and no reuse for the incomplete tail. Revisit it before implementing work stealing. The oversized GPU upload guard (`63ae8b61c`) lets the cache keep smaller entries. It can increase retained GPU memory while avoiding repeat uploads.

The opt-in `EFFECTCRAFT_GOP_HOLDS=1` experiment (`f1b314c33`) shares a packed 8-bit picture inside one parallel quality pass when the renderer gives the same job-local key to consecutive requests in that pass. The subset requires strict CPU rendering of eligible generated layers. No disk reuse, device handoff or packet splice is involved. Each encoder still receives all of its pictures in order. Measure held titles against dense motion, one-frame changes, unknown keys, uneven tails, and automatic renderer selection. Count render calls and compare packed planes, elapsed time, memory and the final timeline before attributing a saving.

## One cold export with periodic motion

Set `EFFECTCRAFT_PERIOD_REPLAY=1` only for an experiment. This path is disabled by default. Request CPU software HEVC Main in Quality mode with audio off, strict footage and no shared queue, hardware or kept cache. Use a progressive classic comp of one to eight ordinary opaque solids with only combined Position animated. No expressions, effects, crop, frame blending, per-layer shutter or per-frame timing log. The usual queue with shared layer caches declines. Other formats, Main10, bitrate mode and unproven inputs keep the ordinary path.

For at most 4,096 output frames, inspect layer activity and exact position bits at every requested time. A complete repeated prefix must align with the encoder key interval, fit 256 frames and divide the movie evenly. Render and encode one prefix. Keep at most 32 MiB of its compressed samples under both the shared accountant and a 64 MiB process cap. Replay requires one undelayed packet per frame with sync at exactly the declared intervals. A failed capture resumes ordinary encoding at the next closed group. Each replayed sample still passes through the writer and cancellation path. No disk caching or new output format.

For 20 repeats of an eight-group period at 15 frames per group this can reduce 160 encoded groups to eight. At least 94.74% of original time would need to scale with that reduction to reach 10× even before proof and storage costs. This is an analytical limit. No speed, memory or correctness result yet. Compare on/off on the same runner, including a change in the last period, an 8-frame window against a 30-frame period, forced capture refusal, cancellation during replay and a partial tail. Compare decoded pictures, timestamps, seek points, progress, finalization, RSS and end-to-end wall time alongside the full scene suite.

## LATTICE development paths

The [unit and cost model](docs/tessera/lattice.md) binds independent GOPs to ordered frame dependencies. An unknown frame prevents a group address. [Action memoization](docs/tessera/merkle.md) can avoid a second key walk on an eligible miss. The new action domain may cause one cold miss for previously cached independent groups. No cache migration or manual deletion is required. The existing file-stamp limitations still apply.

|Entry point|What executes|Limits|
|---|---|---|
|`EFFECTCRAFT_PRIOR_PROBE=sparse`|[Compare stationary tiles](docs/tessera/sparse.md) and convert the dirty subset|Complete aligned cells, exact byte comparison, dense fallback|
|`EFFECTCRAFT_TESSERA_GRAPH=1`|[Eliminate occluded solids](docs/tessera/graph.md) covered by a union of panels|Eligible strict CPU exports with up to 64 layers|
|`EFFECTCRAFT_TESSERA_SINK=1`|[Fuse CPU conversion](docs/tessera/sink.md) including direct float input to Main10|Original float canvas remains. Unsupported geometry uses the existing path|
|`EFFECTCRAFT_ENCODER_PRIORS=1`|[Supply movie priors](docs/tessera/priors.md) and verify equal ProRes rows before skipping conversion|No production motion search or QP control from these priors|
|`EFFECTCRAFT_FANOUT=1`|[Reuse video between adjacent queue copies](docs/tessera/fanout.md) via a private temporary cache|Fresh native destinations, generated projects, no shared disk cache, independent export and audio per file. Cache flush may delay cancellation|
|Native packed GPU readback|[Request maps early and reuse finished buffers](docs/tessera/resident.md)|Up to three pooled slots and 256 MiB. Host copies remain|
|`frontier::export_frontier_async`|[Admit complete passes](docs/tessera/frontier.md) and preserve prior publications|Native fresh destinations with hard links. Cooperative deadlines. Each pass is a complete movie|
|`export_grain_sample_async`|After successful delivery, [send authored controls](docs/tessera/grain.md) for one requested frame to a caller-supplied receiver|Pixels keep all grain. No AV1 synthesis or automatic metadata file|

The following interfaces are available for provider development. Their presence does not imply they are active inside the codecs.

* [Shot allocation](docs/tessera/shot.md) uses caller-provided aligned cuts, GOP caps and rate/distortion alternatives. It accounts for observed overruns separately. Estimates cannot establish that a bitrate stream can be spliced.
* [QP maps](docs/tessera/jnd.md) require semantic coverage and draw from a shared budget. Production backends decline. [Block skip](docs/tessera/skip.md) requires live reconstruction and independent codec approval. There is no linked skip injector.
* The [Linux software adapter](docs/tessera/software.md) is an isolated Rust helper for explicitly supplied SVT-AV1, libaom and Kvazaar executables. No provider is bundled or selected by default. The host still needs provider-specific configuration validation and integration. Distribution, licensing and signing remain with the operator.

All these paths are development source. No speed, quality or memory claim applies to this combined revision.

The [native hardware selector](docs/tessera/hardware.md) accepts ordered `--video-helper API=ABSOLUTE_PATH` arguments. It can reject an invalid configuration and try the next provider before submitting pictures. After submission the movie keeps its chosen encoder. The tree contains the VideoToolbox prototype. The vendor bridge handles H.264 High and HEVC Main or Main10 subject to the platform restrictions above.

The [CPU tile certifier](docs/tessera/cert.md) can inspect a bounded range of opaque translated solids and supported pointwise effects. Its exact proofs end at the composited canvas. Consumers must separately establish conversion, chroma and encoder validity. A bounded colour difference can never authorize an exact copy.

## Second development wave

* [PNG period capture](docs/tessera/arena-png.md) uses `EFFECTCRAFT_PNG_CYCLE=1`. On an eligible cold 8-bit PNG sequence of repeated solid-layer motion it retains one complete period of compressed files in memory, then writes each remaining position through normal output handling. Missing entries resume ordinary rendering. The sequence still incurs every output write.
* [Bounded CPU extraction](docs/tessera/extract.md) inside `EFFECTCRAFT_TESSERA_SINK=1` selects among equivalent crop, composite and packing programs. Unsupported geometry or precision retains the ordinary path.
* [Encoder priors](docs/tessera/arena-1.md) now reach WebM and the hardware submission boundary. VP9 can convert one verified identical row pair. External jobs may decline suggestions without a second submission.
* [Sparse conversion](docs/tessera/arena-3.md) defers a full picture copy until a converted Y, U or V sample changes. It grants no permission to bypass the codec.
* [Direct NV12 and P010LE packing](docs/tessera/arena-4.md) writes into caller-owned pitched planes. Matching hardware jobs can use the raster API directly. An opaque float canvas alone requires 16 bytes per pixel of logical input. With even dimensions, writing NV12 makes the minimum 17.5 bytes per pixel, or 19 for P010. Achieving 12–16 requires avoiding the intermediate float canvas or changing its representation.

All counts and byte estimates in this section describe algorithms. There are no measurements of this combination.

### Repeated groups and helper transport

* [Closed-group replay](docs/tessera/arena-2.md) with `EFFECTCRAFT_SPLICE_REPLAY=1` compares every interior sample of eligible generated solids. In A B A C A, both later A groups can use previously emitted packets. The renderer and encoder stop prefetch at each boundary. Missing packets, uncertain identity or invalid slice order resume fresh encoding. Only complete closed groups of software HEVC Main constant quality are candidates. Splice mode advances audio separately. This is within one cold export. A short tail stays fresh. PNG shares eligibility and reserves its period analysis memory before scanning.
* [VideoToolbox controls](docs/tessera/arena-5.md) in the standalone helper distinguish average rate from quality, read back requested properties and can reject a final video byte count outside a requested tolerance. The [host calibration mode](docs/tessera/proc-vt-intent.md) requests an exact plan and checks its receipts. Matching bytes alone cannot establish visual quality.
* [Software producer ring](docs/tessera/arena-6.md) reuses two I420 slots across threads with separate write and packet credits. The provider process still receives pipes. The Linux MP4 route is available via an explicit program path. Installed binary compatibility and cross-process shared memory remain open.

These changes have no combined runtime, quality or memory measurements.

### Device consumers and deadline scheduling

The [GPU lease API](docs/tessera/arena-7.md) runs a packed-plane compute consumer in the same command buffer as conversion. A credit returns only after completion and release. The histogram provides one concrete consumer. The buffers have separate chroma planes and low-aligned deep codes. Neither an external encoder import nor a zero-copy movie export follows from same-queue consumption.

The [ranked frontier](crates/export/src/frontier/arena-10.md) takes complete caller-specified variants. It prefers final delivery when estimated to fit. Otherwise it ranks admissible previews by predicted quality gain per rerender cost, excluding protected or unknown content. Only a finished movie can be published. Estimates expire and the outcome records late delivery separately from publication. Deadlines remain cooperative. No calibrated gain or timing guarantee has been established.

[Exact picture holds](docs/tessera/arena-9.md) with `EFFECTCRAFT_TESSERA_AFFINE=1` can share one native 8-bit CPU picture when opaque solids hide all motion across a contiguous batch. Every sample must qualify. A previous partial redraw cannot seed a certificate. This path never translates packed pixels or applies a tolerance. It has no timing or coverage result.

[Completed layer reuse](docs/tessera/arena-8.md) with `EFFECTCRAFT_QUEUE_BLUR_REUSE=1` retains at most one 64 MiB CPU blur result for a matching single-picture generated PNG or Targa job in the same open project. Viewer pixels lack strict producer provenance and cannot populate this slot. This has no movie-export performance result.

## Process scheduling and hardware integration

These are development paths. The combined revision has no build, speed, quality or peak memory result. Each linked design specifies the counterexample and the later rejection experiment. Compare against the existing parallel exporter. Keep startup, probe, fallback, staging, drain, sync and publication inside the wall clock.

| Request | Work affected | Boundary |
| --- | --- | --- |
| [`EFFECTCRAFT_STAGE_CREDITS=1`](docs/tessera/proc-credits.md) | Atomically reserve estimated bytes from decode through write and shorten the render window under pressure | The original group and audio clocks stay fixed. The one-frame progress exception prevents a hard RSS guarantee. |
| [`EFFECTCRAFT_PROCESS_RESOURCES=1`](docs/tessera/proc-resources.md) | Limit encoder workers, estimated memory, helper sessions and optional render overlap | `EFFECTCRAFT_PROCESS_SESSIONS=0` declines new hardware sessions in this mode. Refusal happens before opening a helper. |
| [`EFFECTCRAFT_ASYNC_IO=1`](docs/tessera/proc-io.md) | Overlap bounded native movie writes with compute. Drain before seek, final sync and publication | The muxer controls header placement. Existing-file replacement preserves the inode with journaled rollback and remains vulnerable to a crash during final copy. |
| [`EFFECTCRAFT_GOP_SHARDS=1`](docs/tessera/proc-shards.md) | Assign new groups to available encoders and reserve ordered progress for the head | Independent quality groups and eligible opt-in independent AV1 bitrate groups. Global rate history and continuous helpers stay serial. |
| [`GpuActor::start`](docs/tessera/proc-actor.md) | Own the device and service asynchronous histogram readbacks even during idle periods | This consumer analyzes packed planes. It does not feed a hardware encoder. |
| [Foreground registration](docs/tessera/proc-qos.md) | Public exports signal foreground activity through teardown. Shared schedulers arbitrate individual resource requests with aging. | The signal lets idle preparation yield. OS scheduling and third-party driver queues are outside this policy. |
| [`render --warm-batch`](docs/tessera/proc-warm.md) | Amortize CLI process startup across bounded Unix jobs with inherited pipes and fresh sessions | GPU, project and helper state remain job-local. A failed acknowledgement never authorizes a retry. |
| [`Speculator::prepare` and `Speculator::export`](docs/tessera/proc-speculate.md) | Prepare one eligible constant-quality HEVC or AV1 group while idle | A host supplies power readings and an edit generation. Report click latency separately from total work, evictions and discarded preparation. |
| [`--video-helper vt-rate-v1=…`](docs/tessera/proc-vt-intent.md) | Select an exact per-request calibration, verify prepared properties and reconcile drained sample and byte totals | Eight-bit or HEVC Main10 input. Calibration is operator supplied. A late mismatch aborts staging. Equal bytes alone cannot certify visual quality. |
| [Linux H.264 and HEVC provider](helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md) | Probe an explicitly chosen NVENC, QSV, VAAPI or AMF route, then validate packet order, headers and drain | Operator supplies the executable and licensing. Hardware identity depends on the trusted provider. Device support remains unmeasured. |

The MP4 handoff starts after renderer selection on an eligible serial RGB 4:2:0 stream. The GPU produces mapped pictures in order. A one-picture channel bounds the handoff, the encode pool submits each picture with its optional priors, and the normal writer retains the track clock. Replay, shared cache provenance, deferred rendering, and parallel GOP work have separate paths. Queue fences protect abandoned maps. The CPU fallback remains available for a failed render. Once the encoder accepts input its stream cannot switch providers.

For later proof, compare at least ten scene classes on the same runner, including motion, noise, dense effects, titles, transparent edges, deep colour, odd dimensions, repeated pictures, long GOPs and cold external media. Report every scene, geometric mean, worst case, decoded timing and quality, and combined peak memory including children. Test cancellation, contention and storage failure before recommending a default. No aggregate speedup follows by multiplying isolated stage estimates.

## Bounded work on the export path

These are development paths. The combined revision has no measured timing,
memory, quality or compatibility result. Each row names the work that can
disappear and the work a whole-export measurement must still include.

| Regime and control | What can be omitted | What still runs or rules out reuse |
|---|---|---|
| [HEVC MP4 quality holds](docs/tessera/hevc-vfr.md), opt in with `EFFECTCRAFT_HEVC_VFR=1` | Classify generated titles at layer and Hold-key boundaries. Render and encode an independent picture for each new pose. One pose can span many seek intervals. | Check every output timestamp. Mix audio on the original clock, write samples at the seek boundaries and finish the file. Use constant rate for clients that count compressed samples as frames. |
| [AV1 constant-quality groups](docs/tessera/av1-static-groups.md), opt in with `EFFECTCRAFT_AV1_GROUP_REPLAY=1` | Replay a key-aligned group when corresponding packed pictures match. A reversible change history can cover a moving loop. | Rendering, comparison and muxing remain. A late edit can require reconstructing the prefix. Stop on a reconstructed packet mismatch. Held-inter mode takes precedence. |
| [Parallel picture sharing](docs/tessera/switch.md), compare with `EFFECTCRAFT_TESSERA_HOLDS=0` | Within one pass, draw equal strict RGB pictures once on a settled CPU or GPU. Keep read records for each destination. | Compute picture keys and submit each required frame. Exclude dithered planes, missing keys and per-frame logging. This grants no persistent cache hit. |
| [CPU packing](docs/tessera/sink.md), compare with `EFFECTCRAFT_TESSERA_SINK=0` | Eligible native deep crops and high-quality resizes can finish in the Main10 writer. Opt in with `1` for broader row packing, including eligible VP9 and semiplanar inputs. | Keep the requested depth, colour matrix and odd-edge rules. A fresh row draw does not authorize reuse. Count memory spent on the original canvas, staging, scratch and retained pictures separately. |
| Native GPU rendering, compare with `EFFECTCRAFT_GPU_DAMAGE=0` | Retain a generated backdrop and restrict selected shutter and matte work to covered tiles or rows. Nested schedules cannot replace root history. | Unsupported layers still render. Inverted mattes keep their exterior. Report device transfers and comparison costs, including copied baselines. A mapped read still consumes bandwidth. |
| [WebM renditions](docs/tessera/av1-ladder.md) | Compatible live outputs can share drawing and scaling. Matching video can share packets. | Different bitrates require independent encoder histories. Count every requested output, soundtrack and final file. |

For a ten-minute 30 fps fixed card, the HEVC event planner can replace 600
classification batches with one. A stepped title needs an initial schema
check and up to 64 representatives in a second batch. A denser track falls
back to sampling. The 18,000 clock visits remain in either case. Check the
finished encoder description for the proof actually used, IDR calls and
video sample count. A request can finish without using variable durations.

A candidate for a tenfold whole-export gain must eliminate at least 90% of
the original wall time including any new overhead. Compare paired runs at
the same settings and input, cold and warm separately. Include demo, title,
cards, motion, footage, heavy effects, 4K, alpha, 10-bit and odd geometry.
Report per-scene wall time, geometric mean, worst regression, peak RSS,
independent decode, size and quality. Include late edits, a one-frame pulse,
backward seeks, transparent edges, nested expressions and a refused memory
reservation. Reject stale pixels, lost reads, changed timing or a silent
depth downgrade even when the speed target is met.
