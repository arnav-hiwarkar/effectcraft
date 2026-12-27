# H07 prior-export eligibility

Run `python3 -B bench/eligibility.py` for the synthetic model, add
`--mix no-repeat`, `--mix cold-heavy`, `--mix cold-dominant` or
`--mix global-heavy` for sensitivity, or pass a JSONL path for independent
histories. Run `python3 -B -m unittest discover -s bench -p test_eligibility.py`.

## Trace contract

One object per line, with a unique opaque id, scene label and ordered
successful exports. Use pseudonymous identifiers only. This original
illustration models two independently reusable pieces and an unknown.

```json
{"id":"t1","scene":"cuts-only","exports":[{"kind":"cold","contract":"a","wait":13,"pieces":[["p",7],["q",5]]},{"kind":"edited","contract":"a","wait":12,"pieces":[["q",5],[null,6]]}]}
```

Begin with cold, then repeat (unchanged) or small, ripple, global or edited.
Use positive integer baseline waits with reuse disabled, all in one unit.
Each [key, cost] assigns a disjoint avoidable portion of that export's
critical path. Never add overlapping stage timers. Unassigned time remains
fixed. Unknowns (null keys) never hit. For a comparable population include
all cold starts, ineligible exports and unsuccessful lookups. Sample histories
independently of cache outcomes. The reader cannot establish sampling quality,
cost attribution, identity correctness or completeness.

The producer must supply a contract covering the build, resolved output,
encoder state and all stream constraints. Keys must cover ordered pictures,
source versions, placement when required, length and dependency closure.
Supply whole histories for coupled encodes. This models the distinction in
`crates/export/src/kept.rs` between independent, placed and whole units.
It does not validate bitstreams, derive safe keys or enable production reuse.

## Interpretation

Each history starts empty. Only prior exports populate unlimited storage.
No lookup, restore or link cost. Savings are bounded by the input model.
The gate uses total saved / total wait and edited exports with positive
savings / all edited exports. Below 10% or 15% respectively kills that
mix. Fewer than 500 histories or no edits gives insufficient evidence.
Percentiles use nearest rank on per-history saved fractions including cold
starts. Group views overlap. Sensitivity assumes independent availability
per distinct matching key per export at rate r. Expected savings scale by r,
while benefit probability for k distinct matches is 1 − (1 − r)^k.
Real eviction may correlate losses. tenfold_ceiling counts individual
exports where at least 90% of baseline wait could disappear.

The original synthetic generator crosses 20 scene profiles with five
contracts and five histories each for balanced. Each profile specifies
shot count and assumed frame cost, shared across arms to isolate eligibility.
Two frame costs stay fixed. Six-frame shots remain aligned through a whole
shot insertion. PNG uses individual frames, CQ assumes movable closed groups,
AVC assumes position-bound groups and HW assumes complete history only.
Small edits touch one frame except for global expression dependencies.
These are hypothetical partitions and costs. No hardware, renderer, encoder,
cuts passthrough or user population was measured.

| Mix | Histories | Saved wait | Edited benefiting |
| --- | ---: | ---: | ---: |
| Balanced | 500 | 26.81% | 52% |
| Replace repeat with cold | 500 | 17.83% | 52% |
| Four cold-only per ripple history | 500 | 11.48% | 80% |
| Nine cold-only per ripple history | 1000 | 6.28% | 80% |
| All edits global, retain repeats | 500 | 11.00% | 0% |

A surviving synthetic mix justifies collecting traces. It cannot establish
a default policy. The balanced ceiling leaves over 73% of wait in place.
