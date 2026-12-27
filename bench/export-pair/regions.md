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
