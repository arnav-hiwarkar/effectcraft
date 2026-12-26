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
|Exact holds|Yes, once the job has settled on the CPU. Each reused picture passes on the record of the files it was drawn from.|
|Tiles, card holds|Yes, on the same terms.|
|Affine holds, period replay|No. They need a job with no GPU and no disk cache.|
|Splice replay|With its own opt-in, yes for eligible software HEVC on a settled CPU when the disk plan is entirely fresh. A warm or mixed plan keeps disk priority.|
|PNG cycles, matte reuse|No. They need a job with no disk cache.|
|Effect plan, AAC worker|Neither condition stops them.|

So for most of these features a gain measured in a headless run without a GPU or a disk cache says
nothing about the app. Measure both. A job that settles on the GPU uses none of the CPU holds.

## To compare

Export the same project twice in new processes with separate, empty disk caches, once with the
switch and once without. The two files must be byte for byte the same. Report per scene, the
geometric mean and the worst scene.
