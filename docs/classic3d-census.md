# Classic 3D stage census

Set `EFFECTCRAFT_CLASSIC3D_CENSUS=1` on a CPU render or export. Each Classic 3D
run drawn on the CPU writes one `classic3d_census` line to stderr. The census
only measures: it changes no pixels and picks no code path. Runs drawn on the
GPU and Advanced 3D comps write nothing.

| Field | Meaning |
|---|---|
| `planes`, `blurred` | Drawn planes, and those with more than one motion-blur sample |
| `still` | Blurred planes the compositor already draws from one lookup and shading |
| `samples`, `lookups` | Samples asked for, and texture lookups per covered pixel left after existing folding |
| `sample_px`, `lookup_px` | The same, weighted by each plane's output bounds (an upper bound on covered pixels) |
| `casters`, `lights` | Shadow casters and lights used by the run |
| `camera`, `camera_repeats` | Camera evaluations, and those beyond one per distinct shutter time |
| `world`, `project`, `dof`, `source` | Calls of each stage |
| `*_ns` | Elapsed time of a stage, summed over threads |
| `gather_wall_ns`, `composite_wall_ns` | Wall time to prepare the planes, and to shade and blend them |

Reading it:

- Stage times add up across threads, so they can exceed `gather_wall_ns`. Never
  subtract one from the other.
- `dof_ns` and `source_ns` run parallel work inside, and a waiting thread can pick
  up other work, so they are upper bounds.
- `source_ns` covers sources, masks, effects and plug-ins together. It includes
  3D runs in nested comps, which also write their own line. Do not add the two.
- `project` can be lower than `samples`: repeated poses are already reused.
- Track mattes that are 3D layers count in the stages, not in `planes`.
- Lines from frames rendered at the same time interleave and carry no frame number.
