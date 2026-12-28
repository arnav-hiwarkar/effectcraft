# Terra check · #5807 through #4807

Astra medium substituting for Terra · 28 Dec 2026 · Design review only. Sources are [sweep 1](pr-sweep-1.md), [sweep 2](pr-sweep-2.md) and the [#4301 overview](../OVERVIEW-4301.md). Linked PRs had their descriptions checked read-only via gh. No performance claims independently tested.

## Ranked top takes

1. **Prove reuse first (#5807, #4807, #5764).** Replay the 7 failed edits from 15 cases against fresh full-quality renders. Compare every frame and log which dependencies justified each hit. Keep reuse in shadow mode until zero mismatches.
2. **Give visible work first claim on resources (#5397, #5150, #5737).** Coalesce identical requests before dispatch. Measure time to first changed pixel, obsolete work and peak live bytes during two-viewer scrubbing with export active.
3. **Make bounds part of every node (#5409, #4879, #4878, #5439).** Propagate requested regions backward and possible coverage forward. Compare tiled and full results across shutter samples, masks and adjustment layers. Measure skipped work on production scenes.
4. **Contain GPU failures (#5407, #5338, #5739).** Test oversized bindings and transient allocation failure separately. Require correct output, no failed cache entries and GPU eligibility for the next supported request.
5. **Place work using transfer evidence (#4876, #5158, #4954, #4811).** Count bytes and waits from decode through display or packing. Optimize the measured bottleneck before adding parallelism.

## Verdicts in sweep order

The DAG keys immutable results by operation, ordered input identities, evaluated parameters, relevant time samples, region and pixel contract including color, alpha and fidelity. Unknown dependencies force recomputation. Scheduling priority and physical residency stay outside identity. Share CPU/GPU results only under proven equivalence.

| PR | Verdict | Design lesson and fit | Risk or boundary |
|---|---|---|---|
| #5807 | Take | Extend WASM build comparisons to node outputs and every sink. Pair pixel diffs with work counts and repeated quiet timings. | Timing noise can hide regressions. Separate cold compilation from warm execution. |
| [#5764](https://github.com/storytold/effectcraft/pull/5764) | Adapt | Compare ordered active layers between in/out cuts to narrow revalidation. Require matching DAG inputs before reuse. | Index-seeded expressions, camera selection and other-time reads can change outside crossed spans. |
| #5745 | Adapt | Apply a live user ceiling to scheduler CPU permits across decode, helpers and render tasks. | Nested pools can exceed it. Thread counts alone cannot bound memory. |
| [#5739](https://github.com/storytold/effectcraft/pull/5739) | Adapt | Stage outputs until GPU success. On OOM drain affected work, reclaim, retry once at lower concurrency, then use equivalent CPU execution. | Shared speculative results contaminate siblings. Bound repeated failures and handle device loss separately. |
| #5737 | Take | Feed Linux pressure into the shared governor. Pause speculative admission and trim reclaimable stores with hysteresis. | Delayed signals and pinned decoder or plug-in buffers limit recovery. Keep reservations. |
| [#5439](https://github.com/storytold/effectcraft/pull/5439) | Adapt | Reserve accumulator and sample scratch by bytes. Stream text and shape samples in stable order after finding union bounds. | Measuring then redrawing doubles work and requires repeatable evaluation. Budget the union too. |
| #5409 | Take | Bound blur to the transformed union of sampled coverage plus filter reach on both backends. | A single pose clips fast motion. Expand for masks and use full extent for unknown reach. |
| [#5407](https://github.com/storytold/effectcraft/pull/5407) | Take | Check actual device binding limits before dispatch. Tile when valid or decline only the affected operation. | Free VRAM cannot fix an oversized binding. Adjustments may require the entire backdrop. |
| #5397 | Take | Promote shared prerequisites for any visible viewer above idle fill. Cancel stale work at safe boundaries after its last consumer leaves. | Continuous scrubbing can starve other viewers or export. Reserve fair progress. |
| [#5338](https://github.com/storytold/effectcraft/pull/5338) | Take | Bound Classic 3D comparisons, table growth and particle × step work before or during expansion. | CPU fallback also needs limits. Never silently truncate simulation or geometry. |
| #5160 | Reject | Discard the fixed 1/16 per-cache rule. Allocate elastic shares from one budget using live reservations and reuse value. | Many instances multiply caps while a lone hot cache may thrash. |
| #5158 | Adapt | Price CPU/GPU runs across the whole effect chain using source residency, transfer cost and sink location. | First-effect placement alone misses hardware decode and profitable GPU tails. |
| #5150 | Take | Give viewers and other sinks leases on results. Release obsolete series after a pressure-sensitive grace period, retaining valid disk hits. | Undo churn and shared consumers make eager deletion costly. Respect GPU completion fences. |
| [#4954](https://github.com/storytold/effectcraft/pull/4954) | Adapt | Expose a snapshot-based GPU surface to FilmCraft as another sink. Reserve slots and bytes together against current limits. | Parallel viewers can race budget changes. Preserve host permissions, surface lifetime and missing-effect errors. |
| #4876 | Take | Trace uploads and readbacks by DAG edge, bytes, cause and wait across CLI, preview and helpers. | Forced synchronization distorts timings. Keep tracing observational. |
| #4880 | Ignore | Leave branchless premultiplication to kernel profiling. Specify alpha representation and rounding at conversion edges. | Low architectural leverage. Changed rounding can break byte parity. |
| #4879 | Take | Composite only final painted bounds after stroke, shadow, blur and mask expansion where transparent source leaves destination unchanged. | Stencil or destination-changing modes can affect pixels outside paint. |
| [#4878](https://github.com/storytold/effectcraft/pull/4878) | Take | Derive Curves coverage from evaluated parameters. Preserve sparse text and shape extent when alpha maps zero to zero and transparent RGB is unobservable. | Lifted alpha requires full layer coverage. Later channel reads may expose hidden RGB. |
| [#4811](https://github.com/storytold/effectcraft/pull/4811) | Adapt | Fuse crop and padding into supported GPU YUV packing. Read back only packed planes. Keep conversion at the sink. | Verify chroma alignment, matrix, range and padding. Fall back for unsupported depth, resize or coded dimensions. |
| [#4807](https://github.com/storytold/effectcraft/pull/4807) | Take | Pass purpose and draft through effect and helper requests. Key observable differences at affected nodes so independent upstream work still shares. | Draft must never satisfy final. Purpose alone cannot describe stateful sequence history. |
