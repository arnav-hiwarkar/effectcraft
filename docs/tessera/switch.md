# One switch for the exact features

**Unmeasured. No speed claim.** Off by default.

`EFFECTCRAFT_TESSERA=1` turns on, for one process, the export features that are meant to leave the
file unchanged: exact holds, card holds, tiles, affine holds, the effect plan, the AAC worker,
HEVC period replay, PNG cycles and matte reuse. A feature's own variable wins over it, so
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
|Affine holds, period and splice replay|No. They need a job with no GPU and no disk cache.|
|PNG cycles, matte reuse|No. They need a job with no disk cache.|
|Effect plan, AAC worker|Neither condition stops them.|

So for most of these features a gain measured in a headless run without a GPU or a disk cache says
nothing about the app. Measure both. A job that settles on the GPU uses only the grouping
by picture key, and nothing is carried from one pass to the next.

## To compare

Export the same project twice in new processes with separate, empty disk caches, once with the
switch and once without. The two files must be byte for byte the same. Report per scene, the
geometric mean and the worst scene.
