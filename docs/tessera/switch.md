# One switch for the exact features

**Unmeasured. No speed claim.** Off by default.

`EFFECTCRAFT_TESSERA=1` turns on, for one process, the export features that are meant to leave the
file unchanged: exact holds, card holds, tiles, affine holds, the effect plan, the AAC worker,
HEVC period replay, group repeats, sequence repeats, PNG cycles and matte reuse. A feature's own variable wins over it, so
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
|Sequence repeats|Yes, for strict CPU image sequences with a disk cache. Each hit needs a file already stored in an earlier batch of this job.|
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

## Sequence repeats

`EFFECTCRAFT_TESSERA_SEQUENCE_REPEATS=1` lets a first export reuse a picture that
returns after a cut or at irregular intervals. The lookup covers PNG, Targa,
TIFF, JPEG and EXR. It runs after renderer selection on eligible CPU jobs.
It leaves in-memory holds, active PNG cycles and per-frame logging alone.

At each batch, earlier exports keep priority. For a remaining picture, the
writer's full frame and output key must match a previous capture in this job.
The reader checks the sealed file, packet layout and original source stamps.
If the write is still pending or any check fails, the picture renders normally.
A reload stops new same-job lookups. The export validates the sources of
files already used again before publishing replacements.

The encoder label counts files reused within this sequence after successful
writes. The earlier-export count stays separate. Compare both a recurring
scene and continuous motion. Each new address can cost an extra key walk and
source checks, and replay still pays for disk reads and destination writes.

On a fully warm CPU sequence the same switch also recognizes two to eight
distinct files when the number of runs is at least ten times the number of
files. Every position must name a complete file. The planner checks each
distinct header once and the reader loads each file on its first use. The
set shares a 64 MiB limit and respects smaller job budgets. Each batch
rechecks the original source snapshots of the files it uses. If the set
does not fit, ordinary cache reads resume. Destination files stay independent.

## To compare

Export the same project twice in new processes with separate, empty disk caches, once with the
switch and once without. The two files must be byte for byte the same. Report per scene, the
geometric mean and the worst scene.
