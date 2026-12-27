# One switch for the exact features

**Unmeasured. No speed claim.** Native exports enable sequence repeats,
PNG cycles, generated sequence poses and matte reuse by default.
`EFFECTCRAFT_TESSERA=0` disables these defaults. A feature's own switch
still has priority.

Eligible strict RGB frames in one parallel group pass that share a picture key also draw
once by default. Set `EFFECTCRAFT_TESSERA_HOLDS=0` or `EFFECTCRAFT_TESSERA=0`
to turn that off.

`EFFECTCRAFT_TESSERA=1` turns on, for one process, the export features that are meant to leave the
file unchanged: exact holds, card holds, tiles, affine holds, the effect plan, the AAC worker,
HEVC and AV1 period replay, group repeats, sequence repeats, PNG cycles, generated poses and matte reuse. A feature's own variable wins over it, so
`EFFECTCRAFT_TESSERA=1 EFFECTCRAFT_TESSERA_TILES=0` turns on all but tiles. The list is in
`crates/export/src/switch.rs`.

Not in it, on purpose:

* the CPU sink (`EFFECTCRAFT_TESSERA_SINK`), which can run alongside card holds but still needs paired measurements.
  With this variable unset, native deep RGB Main10 planar jobs on a settled CPU can pack cropped or
  high-quality resized frames directly. Set it to `0` to compare with staged packing or `1` to also
  enable the broader sink experiment. The encoder timing label counts successful direct Main10 packs,
  including repeated work in separate passes. Unsupported geometry still uses staged packing.
  Eligible strict software HEVC jobs can also pack [byte rows](sink.md) directly at native
  even geometry. The encoder description counts successful row packs. Setting the sink to
  `0` disables both automatic paths. The umbrella opt-out also disables automatic HEVC byte rows.
* parallel image sequences, controlled independently by `EFFECTCRAFT_SEQUENCE_PARALLEL`
* splice replay, even groups, encoder priors, saliency, AV1 holds and PNG levels, which change the file
* GPU switches and the memory and process budgets, which need their own trials

## What reaches an export from the app

The app attaches a GPU, layer caches and, by default, a disk cache to every export.

|Feature|Runs in such a job|
|---|---|
|Exact holds, one stream|Yes, once the job has settled on the CPU. Each reused picture passes on the record of the files it was drawn from.|
|Exact holds, parallel groups|Settled CPU or GPU jobs with strict footage and undithered RGB-to-4:2:0 input can group a pass by picture key. Missing keys require their own draws. Per-frame logging, ProRes and VP9 with alpha stay on the ordinary path.|
|Tiles, card holds|Yes, on the same terms.|
|Generated poses|Yes for a cold or absent disk cache after the CPU is selected. Every pose must match a picture in the first eight positions.|
|Sequence repeats|Yes, for strict CPU image sequences with a disk cache. Each hit needs a file already stored in an earlier batch of this job.|
|Group repeats|Yes, and only there: they need the disk cache. With a settled CPU renderer or a single GPU encoding lane.|
|Affine holds|Yes for movies settled on the CPU. The held picture carries its file record across batches.|
|HEVC and AV1 MP4 period and splice replay|Eligible generated artwork on a settled CPU when the disk schedule leaves the entire movie fresh. AV1 requires 8-bit Main and no held-inter mode.|
|PNG cycles|Yes for proven loops of generated solids on the CPU when the disk cache supplies no frames. The first full period can start after Auto chooses the CPU.|
|Matte reuse|Yes for native PNG, libdeflate PNG, JPEG XL, QOI and EXR alpha-only files. Each newly rendered frame keeps its own source record.|
|Effect plan, AAC worker|Neither condition stops them.|

So for most of these features a gain measured in a headless run without a GPU or a disk cache says
nothing about the app. Measure both. A job that settles on the GPU uses only the grouping
by picture key, and nothing is carried from one pass to the next.

## Group repeats

A closed group in a constant quality HEVC, AV1 or VP9 movie is stored in the disk cache under a key
made of its pictures, not of its place. When a later group of the same movie shows the same
pictures, it is read back instead of being rendered and encoded. That covers long stills and loops
that line up with the keyframe interval, for any layer type the disk cache can name a picture of.

* It does nothing for H.264, bitrate movies, ProRes or image sequences, for comps with expressions
  or third-party effects, or for a loop that does not line up with the interval.
* Unsettled renderer trials and parallel GPU groups retain their original batching. Splitting
  those runs could select a different compositor or change where conversion rounds samples.
* A repeated group must carry the same source stamps as its original. Exhausting the source
  record budget or encountering a replacement with other dependencies restores normal encoding.
* The plan costs one more walk over the frames' keys before the export starts.
* Repeats are only taken out where that adds no round of groups encoded side by side.
* Each repeat waits up to 250 ms only for its own pending key. If the earlier group was not
  stored, the rest of the run is encoded as before, except that it starts at that point.

The timing label separates frames planned for repeated groups from frames loaded after
packet and source validation. Another writer may have published the same key. Loaded frames
can still be cancelled before delivery. The separate in-memory packet replay count covers
samples handed to the muxer.

## Repeating matte animation in MP4

Use `EFFECTCRAFT_SPLICE_REPLAY=1` and `EFFECTCRAFT_TESSERA_HOLDS=1` with strict CPU rendering and native-size RGB output. Choose software AV1 Main 8-bit or HEVC in quality mode. The repeating animation must line up with complete keyframe groups. An independent soundtrack keeps advancing during replay.

For generated artwork with a track matte or Preserve Transparency, the planner can compare the complete stack, including hidden solid or fixed-shape matte providers. Every active layer contributes position, opacity, keyed 2D rotation and any supported tint control. The comparison keeps the backdrop for Screen and Preserve Transparency. It ignores no position on the basis of coverage. This proof declines nested mattes, adjustment layers, expressions, motion blur, external pictures and unsupported effects. A separate solid-only planner can handle some shutter samples.

To isolate this path, set `EFFECTCRAFT_TESSERA_REPEATS=0` and `EFFECTCRAFT_AV1_HOLDS=0`. Start each trial with an empty cache. Repeat a 30-frame animated matte twenty times at a 30-frame key interval. Compare the file against an export with splice replay off. With full admission, 570 of 600 pictures can come from the first group. Change only the matte opacity halfway through one later group. That group must encode fresh, leaving at most 540 replayed pictures. Seek across the changed exposure and compare the decoded frames in both directions. Record wall time through publication, peak memory and actual mux counts. The pose planner can stop early under its time budget, and the packet budget can refuse a source. These counts are predictions, not measurements.

## Sequence repeats

`EFFECTCRAFT_TESSERA_SEQUENCE_REPEATS=1` lets a first export reuse a picture that
returns after a cut or at irregular intervals. The lookup covers PNG, QOI,
JPEG XL, Targa, TIFF, JPEG and EXR. It runs after renderer selection on eligible CPU jobs.
It leaves in-memory holds, active PNG cycles and per-frame logging alone.

At each batch, earlier exports keep priority. For a remaining picture, the
writer's full frame and output key must match a previous capture in this job.
The reader checks the sealed file, packet layout and original source stamps.
If the write is still pending or any check fails, the picture renders normally.
A reload stops new same-job lookups. The export validates the sources of
files already used again before publishing replacements.

If no earlier export supplied any files, the first verified read of a
returning picture can stay in memory for later batches. The reader keeps
up to eight files within 64 MiB and any smaller job budget. Each batch
rechecks the original source evidence for the files it uses. A new pose
between two hits still renders in its own position. Pending writes never
block the reader. If the set fills or validation fails, ordinary reads
and fresh renders take over.

The encoder label counts files reused within this sequence after successful
writes. The earlier-export count stays separate. Compare both a recurring
scene and continuous motion. Each new address can cost an extra key walk and
source checks. Every destination still needs an independent write.

On a fully warm CPU sequence the same switch also recognizes two to eight
distinct files when the number of runs is at least ten times the number of
files. Every position must name a complete file. The planner checks each
distinct header once and the reader loads each file on its first use. The
set shares a 64 MiB limit and respects smaller job budgets. Each batch
rechecks the original source snapshots of the files it uses. If the set
does not fit, ordinary cache reads resume. Destination files stay independent.

## Lossless image sequences

Choose a format from the Output Module menu or use the same value with
`effectcraft-cli render --format` or the `renderQueue.add` command. These
choices work independently of the Tessera switch.

| Format argument | Files | Stored samples | Alpha |
| --- | --- | --- | --- |
| `png` | .png | 8 or 16 bits | Straight, premultiplied or gray matte |
| `png-libdeflate` | .png | 8 or 16 bits | Same choices as ordinary PNG |
| `qoi` | .qoi | 8 bits | Straight or gray matte in RGB |
| `jxl` | .jxl | 8 or 16 bits | Straight or gray matte |

The CLI takes `--channels rgb`, `--channels rgba` or `--channels alpha`.
Select 16 bits with `--still-depth 16` or `"stillBitDepth": 16` in a queue
command. QOI always uses eight bits. Lossless refers to the packed integer
samples. Float values outside the display range are clipped. Use linear EXR
for a floating-point handoff. Confirm that the receiving application decodes
the chosen format and preserves alpha.

A .png path selects ordinary PNG by default. The explicit libdeflate writer
requires a native build, uses level 1 and ignores `EFFECTCRAFT_PNG_LEVEL`.
It buffers a whole filtered frame and one compressed stream. It uses Sub
filtering and Up for identical adjacent rows. The two PNG writers keep
separate disk cache entries even when the output extension matches.

## Image sequence controls

Strict native file exports can overlap a limited GPU render queue with
compression for PNG8, libdeflate PNG8, JPEG XL8, QOI and EXR or packing
for Targa. Set `EFFECTCRAFT_SEQUENCE_PARALLEL=0` to opt out. CPU frames
already run in parallel. PNG16 stays excluded after a negative trial.

Use `EFFECTCRAFT_SEQUENCE_POSES=1` for nonperiodic returns to generated
artwork. This path requires a strict CPU job with native-size 8-bit
output and no selected files from an earlier export. It accepts PNG,
libdeflate PNG, QOI, lossless JPEG XL, Targa and TIFF. A supported stack
can contain solids, fixed shapes or plain bundled titles. Actual footage,
motion blur, expressions, skipped destinations, per-frame logs, memory
sinks and a new pose after the first eight frames disable this path.
RGBA and alpha-only files compare every active layer's position, including
covered artwork. A generated track matte or Preserve Transparency makes
the classifier compare the entire stack for RGB too. This includes hidden
solid or fixed-shape providers and the backdrop for Screen. A provider
with its own track matte disables replay.

The desktop queue's attached movie provider never encodes
these stills and does not veto their reuse.

The classifier compares each window with the same eight prefix frames.
It examines the entire remaining range (20 to 4096 frames). The prefix
through the last new pose is rendered normally. There must be at least
ten runs per prefix frame. A missing source record or a capture beyond
the 16 MiB limit falls back to ordinary rendering. File delivery still
checks cancellation and writes independent destinations. The encoder
report counts successfully replayed files as reused within this sequence.

Compare `sequence_probe` modes `rgb shuffle hd 100`, `qoi-rgb shuffle hd 100`
and `jxl-rgb shuffle-title hd 100` in separate empty folders, toggling
only the pose switch. Use `rgb shuffle-cut hd 100` to add a new last pose.
Disable PNG cycles and disk sequence repeats to isolate the comparison.
The estimated reduction from 100 to three draws assumes an immediate CPU
choice and a baseline that draws each position. Timing is unmeasured.

Use `EFFECTCRAFT_PNG_CYCLE=1` to isolate PNG8 cycles. The proof checks every requested
frame, including a partial final repetition. A missing or incomplete source record on a
cached job cancels replay. The encoder description reports planned and written repeats
separately from files reused from an earlier export.

Use `EFFECTCRAFT_SEQUENCE_MATTE_REUSE=1` to isolate alpha-only compression reuse.
Both PNG writers, JPEG XL and QOI compare every final 8-bit gray sample, including
partial CPU draws. QOI expands gray to RGB only on a miss. Deep PNG, deep JPEG XL
and EXR compare the rendered float coverage bits. Workers can encode independently while the first
file is still being prepared. The encoder description counts actual matches. These
jobs still render the source and write each requested file.

The `sequence_probe` example accepts a new output directory, output mode, scene and
optional size (`odd`, `hd`, `4k`) and frame count. Compare `rgb cards` with `rgb pulse` for a 31-frame loop and a
changed last frame. Compare `matte covered`, `matte footage` and `matte title` for
moving color over an opaque solid, a decoded generated PNG and text. Each uses the
CPU compositor and a fresh disk cache. The reported export time excludes setup and
the final cache flush. Check whole-process time as well as file identity.

For a cold 100-frame comparison use separate empty destinations for
`png moving hd 100`, `png-libdeflate moving hd 100`, `qoi moving hd 100`
and `jxl moving hd 100`. Repeat with `4k`, then compare `png16`,
`png-libdeflate16` and `jxl16` on the same input. These modes write RGBA.
Append `-rgb` or `-matte` before the depth suffix to change channels.
Use `fixed` for a 1024-level coverage ramp, `cut` for a last-pixel change,
and `grain` and `heavy` for less compressible and compute-heavy controls.
Compare decoded samples against ordinary PNG using an independent decoder
at the original depth. Check all three gray components for QOI mattes.
Report total bytes, wall time and peak memory. The sequence timer includes
rendering and file writes, so it cannot isolate codec throughput.

## Reading repeat receipts

In `effectcraft-cli render --json`, read `rendered[].timing` for the first output.
In a queue reply, read `items[].last_outputs[].receipt.timing` for each successful
segment. Unscheduled routes are absent. `reused_frames` counts earlier exports
separately.

* `group_repeats` compares `planned_frames` with `loaded_frames`. Its optional
  `first_miss` gives the zero-based destination `frame` within this segment and
  the `stage` that declined reuse. One miss can send several groups back to the encoder.
* `packet_replay` compares `planned_frames` with `muxed_frames`. Its optional
  `first_miss` names the first observed packet replay refusal. A short count alone cannot identify a cause.
* For multiple outputs or segments, the CLI adds `rendered[].repeatSummary` if
  either route was planned. It totals the two routes separately and locates
  each first miss by one-based module and segment. A null miss means none
  was observed. The summary already includes the first output.

|Observed stage|What to check|
|---|---|
|`KeyUnavailable`, `NotStored`, `NotReady`|Check renderer and key eligibility, whether the original was recorded, or whether its cache entry became visible, respectively.|
|`Admission`, `BufferLimit`|Check the group boundary, cache revision and entry metadata, or the buffered group size limit.|
|`CacheChanged`, `Read`, `PacketTiming`|Check invalidation during the read, entry and dependency validation, or sample order and timing.|
|`OriginalMissing`, `SourcesDiffer`, `ProofBudget`|Check original stamp availability, changed dependencies, or the snapshot retention budget.|
|`Storage`, `Capture`, `RenderState`, `GroupUnavailable`|Check movie packet storage, captured packet layout, continued CPU render eligibility, or completeness of the selected group.|

## To compare

Export the same project twice in new processes with separate, empty disk caches, once with the
switch and once without. The two files must be byte for byte the same. Report per scene, the
geometric mean and the worst scene.
