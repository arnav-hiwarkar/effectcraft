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
|Affine holds, period and splice replay|No. They need a job with no GPU and no disk cache.|
|PNG cycles|Yes for proven loops of generated solids on the CPU when the disk cache supplies no frames. The first full period can start after Auto chooses the CPU.|
|Matte reuse|Yes for native PNG and EXR alpha-only files. Each newly rendered frame keeps its own source record.|
|Effect plan, AAC worker|Neither condition stops them.|

So for most of these features a gain measured in a headless run without a GPU or a disk cache says
nothing about the app. Measure both. A job that settles on the GPU uses none of the CPU holds.

## Image sequence controls

Use `EFFECTCRAFT_PNG_CYCLE=1` to isolate PNG8 cycles. The proof checks every requested
frame, including a partial final repetition. A missing or incomplete source record on a
cached job cancels replay. The encoder description reports planned and written repeats
separately from files reused from an earlier export.

Use `EFFECTCRAFT_SEQUENCE_MATTE_REUSE=1` to isolate alpha-only compression reuse. PNG8
compares every final gray sample, including partial CPU draws. PNG16 and EXR compare
the rendered float coverage bits. Workers can encode independently while the first
file is still being prepared. The encoder description counts actual matches. These
jobs still render the source and write each requested file.

The `sequence_probe` example accepts a new output directory, output mode, scene and
optional `4k` size. Compare `rgb cards` with `rgb pulse` for a 31-frame loop and a
changed last frame. Compare `matte covered`, `matte footage` and `matte title` for
moving color over an opaque solid, a decoded generated PNG and text. Each uses the
CPU compositor and a fresh disk cache. The reported export time excludes setup and
the final cache flush. Check whole-process time as well as file identity.

## To compare

Export the same project twice in new processes with separate, empty disk caches, once with the
switch and once without. The two files must be byte for byte the same. Report per scene, the
geometric mean and the worst scene.
