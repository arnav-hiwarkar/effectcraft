# One switch for the exact features

**Unmeasured. No speed claim.** Off by default.

`EFFECTCRAFT_TESSERA=1` turns on, for one process, the export features that are meant to leave the
file unchanged: exact holds, card holds, tiles, affine holds, the effect plan, the AAC worker,
HEVC period replay, group repeats, PNG cycles and matte reuse. A feature's own variable wins over it, so
`EFFECTCRAFT_TESSERA=1 EFFECTCRAFT_TESSERA_TILES=0` turns on all but tiles. The list is in
`crates/export/src/switch.rs`.

Not in it, on purpose:

* the CPU sink (`EFFECTCRAFT_TESSERA_SINK`), because card holds stand aside when it is on
* parallel image sequences, which lost on 16-bit PNG and have no wide measurement
* splice replay, even groups, encoder priors, saliency, AV1 holds and PNG levels, which change the file
* GPU switches and the memory and process budgets, which need their own trials

## What reaches an export from the app

The app attaches a GPU, layer caches and, by default, a disk cache to every export.

|Feature|Runs in such a job|
|---|---|
|Exact holds, one stream|Yes, once the job has settled on the CPU. Each reused picture passes on the record of the files it was drawn from.|
|Exact holds, parallel groups|Yes, on the CPU and on the GPU, for any comp. The frames that one pass asks for are grouped by the renderer's picture key and each picture is drawn once. 4:2:0 encoder input only, so not ProRes or VP9 with alpha.|
|Tiles, card holds|Yes, on the same terms.|
|Group repeats|Yes, and only there: they need the disk cache. With a settled CPU renderer or a single GPU encoding lane.|
|Affine holds, period and splice replay|No. They need a job with no GPU and no disk cache.|
|Matte reuse|Yes. Every picture is still drawn and compared, and each file is stored in the disk cache as before.|
|PNG cycles|No. They need a job with no disk cache: a replayed file has no record there, so the next export would be slower.|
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
can still be cancelled before delivery. Only the separate HEVC packet replay path counts
samples handed to the muxer.

### Reading repeat receipts

In `effectcraft-cli render --json`, read `rendered[].timing` for the first output.
In a queue reply, read `items[].last_outputs[].receipt.timing` for each successful
segment. Unscheduled routes are absent. `reused_frames` counts earlier exports
separately.

* `group_repeats` compares `planned_frames` with `loaded_frames`. Its optional
  `first_miss` gives the zero-based destination `frame` within this segment and
  the `stage` that declined reuse. One miss can send several groups back to the encoder.
* `packet_replay` compares `planned_frames` with `muxed_frames`. Its optional
  `first_miss` names the first HEVC refusal. A short count alone cannot identify a cause.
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
|`Storage`, `Capture`, `RenderState`, `GroupUnavailable`|Check HEVC packet storage, captured packet layout, continued CPU render eligibility, or completeness of the selected group.|

## To compare

Export the same project twice in new processes with separate, empty disk caches, once with the
switch and once without. The two files must be byte for byte the same. Report per scene, the
geometric mean and the worst scene.
