# Damage and occlusion census

Build the [paired CPU caller](README.md) from the same driver in both archives.
Use the 0.27.1 executable as the first argument and the instrumented tree as the
second. Use a work directory with room for both uncompressed movies.

```sh
python3 -B bench/export-pair/regions.py "$OUT/base" "$OUT/head" moving 1920 1080 6 --work "$OUT"
python3 -B bench/export-pair/regions.py "$OUT/base" "$OUT/head" hidden 640 360 6 --work "$OUT"
python3 -B bench/export-pair/regions.py "$OUT/base" "$OUT/head" exposed 640 360 6 --work "$OUT"
```

Supply known interior shot starts in output-frame coordinates with `--cuts`,
for example `--cuts 17 43`. These are analysis boundaries. The checker
charges a full canvas at each start and excludes the cross-cut transition.
It neither changes the export nor infers cuts from pixel differences.
A ripple edit needs the corresponding shifted cuts. No fixed cadence, encoder
hints, splice eligibility or cache hits are implied.

The checker clears inherited EffectCraft switches, sets
`EFFECTCRAFT_SPLIT_CENSUS=1` and disables split draws on the candidate.
It compares every decoded RGB frame against the baseline and rejects a
changed pixel outside the reported pre-draw footprints. Only even RGB24 raw
movies qualify. Keep timing runs separate with all instrumentation disabled.

* `box_px` counts the original draw area and `planned_px` the proposed
  two-clip draw. Neither is a count of changed pixels.
* `union_px` merges overlapping chroma-aligned footprints, including both old
  and new positions. This is an area model. It excludes scheduling, duplicated
  layer evaluations and copies. The ordinary split search still stops at 32
  footprints. The diagnostic can report 128. An incomplete walk or overflow
  yields `unknown`. A hold, bypassed walk or absent row yields `missing`.
  Both charge a full canvas to the union estimate. An explicit empty list
  is a checked zero. Do not infer coverage from a run with no complete rows.
* `cpu_events` counts actual CPU draw visits across the entire process, including
  nested passes and multiple clips. `candidates` counts layers at the solid
  culling step. `overwritten` counts removed solid writers, `solid` the
  remaining layers dropped below a solid cover, and `footage` only those
  skipped after the opaque picture succeeds. `opacity` and `outside` count
  individual early returns. A pass served by the backdrop cache can bypass
  these checks. These totals do not count unique layers or saved wall time.

## Covered pictures and window grades

For an isolated comparison, pass the same new binary twice. The first run
clears all experiment switches. For the release comparison, stage the same
driver in the 0.27.1 archive and use that executable first.

```sh
python3 -B bench/export-pair/regions.py "$OUT/head" "$OUT/head" hidden 640 360 6 --covered-holds
python3 -B bench/export-pair/regions.py "$OUT/head" "$OUT/head" exposed 640 360 6 --covered-holds
python3 -B bench/export-pair/regions.py "$OUT/head" "$OUT/head" graded-cover 640 360 6 --covered-holds
python3 -B bench/export-pair/regions.py "$OUT/head" "$OUT/head" graded-patch 640 360 6 --window-grades
```

The positive controls fail if the requested proof or window fusion never
runs. `cover_keys` counts successful key evaluations, which may be repeated
by different passes. `unique_rgb` counts distinct decoded pictures.
`window_fused_runs` requires at least two adjustments on one retained
window. A whole-canvas lookup and a single grade are separate events.
Use `EFFECTCRAFT_TESSERA_COVERED_HOLDS=1` or
`EFFECTCRAFT_TESSERA_WINDOW_GRADES=1` individually without the census for
paired timing. Neither switch is enabled by default.

## Completed damage bands

Stage this caller on both revisions. The demo selectors use the original
Intro, Lower Third and 3D Showcase compositions at their native resolution.
The paired driver starts at source frame 12. These are bundled workloads.
Report external project movies separately.

```sh
for scene in demo demo-lower demo-3d moving cards; do
    python3 -B bench/export-pair/regions.py "$OUT/base" "$OUT/head" "$scene" 1920 1080 60 --bands --work "$OUT" || exit 1
done
```

With `--bands`, the candidate executes the pair and band planner. The reader
requires a shared-render batch receipt for every output index, exactly once.
It reconciles completed region draws against the proposed area per frame
before counting any savings. A bypass or an old binary without the receipts
cannot produce a zero-hit result. A verified hold contributes a transition
without a split. The diagnostic still prices missing proof rows conservatively.

Divide `cpu_events.split_draws` by `cpu_events.transitions` for the executed
frequency. Sum both counts separately across scenes before dividing. A shot
with no transitions has no frequency. `regions_2`, `regions_3` and
`regions_4` count draws by clip count. Two clips may come from either planner.
`saved_box_pixels` counts the difference from the original box on those
transitions. All these counts exclude transitions across supplied cuts.

## Visible changes in an existing raw export

```sh
python3 -B bench/export-pair/visibility.py "$OUT/intro.mov" 1920 1080 60
```

The independent screen accepts RGB24 raw movies and the same optional
`--cuts`. Each changed 2×2 cell grows by one cell per side. On each axis
the screen groups touching projections, rejecting more than four groups,
boxes below 65,536 pixels and savings of one third or less. It charges a
full canvas per shot start and zero pixels for unchanged transitions.
`visible_model.grouped` counts transitions with a qualifying gap. Both area
totals include cold starts. Changed pixels can hide covered layers or leave
gaps inside a larger layer footprint. This model cannot prove clip safety,
predict renderer admissions or establish a timing improvement. Measure
wall time separately with logging off.

## Nested CPU work before the frame workers start

Stage the updated caller on both revisions. Use a multi-frame render
window so the shared-source planner runs. The marker moves in all three
panel scenes. The opaque panel leaves at output frame 3 in the reveal.

```sh
export RAYON_NUM_THREADS=2
for scene in pre-covered pre-panels pre-seam pre-translucent pre-reveal pre-blur pre-echo; do
    python3 -B bench/export-pair/regions.py "$OUT/base" "$OUT/head" "$scene" 640 360 8 --work "$OUT" || exit 1
done
```

The checker requires zero nested warm calls behind the opaque panel,
actual preparation through a translucent panel and both phases on reveal.
It checks all decoded frames. `nested_covered` counts excluded sample
demands and `nested_warm_calls` counts preparation calls. Multiple demands
can share one call. Neither counter measures saved renders. For blur and
Echo, `nested_reductions` requires a smaller buffer after trimming.
`nested_trim_pixels` sums removed pixels across calls, including historical
Echo inputs. It does not include any saving before the trim itself.


`pre-panels` splits the opaque cover into two abutting solids. The moving
marker keeps the composition live. `pre-seam` shifts just the right panel
one pixel outward, exposing a full-height column of the blurred precomp.
Require zero warm calls with the closed seam and positive demand with
the open seam, plus decoded parity against the same caller on both builds.
