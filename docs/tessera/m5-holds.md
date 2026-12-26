# M5 certified movie holds

The [later hold experiment](astra20-hold-elision.md) extends the original scope below.

## Hypothesis and source finding

A short cycle of generated cards can return to the same pose after an intervening
picture. Rendering and packing one representative of each exact pose could save
work on both sides of a cut, including in a parallel GOP pass. This is unmeasured.

At 017edb326, the shared movie loop groups adjacent renderer keys. Its optional
opaque cover certificate accepts a whole contiguous batch or declines it.
The optional GOP experiment groups consecutive equal keys in scheduler order.
Neither groups A, B, A into two draws. A GOP pass may ask for indices a key
interval apart. Each encoder still needs its own input at its actual index.

## Counterexamples and proof

Equal endpoints can hide a one-frame pulse. Equal source times can have
different blended spans. Unkeyed shape wiggles and per-character selectors can
read the clock with constant properties. Even an inactive solo can suppress
another layer. Inspect every requested progressive sample and validate every
layer, including trimmed ones. Compare exact active sets and evaluated numeric
inputs within a single immutable job. No digest, advisory bound, or inference
about skipped indices grants reuse.

Keep the native experiment behind `EFFECTCRAFT_TESSERA_HOLDS=1`. Restrict
it to settled strict CPU movies at native RGB size, 8 bpc, with job-local
caches and a fixed undithered 4:2:0 conversion. Admit independent solids and
a bounded list of static shape primitives with normal blending. Reject text
(font resolution), files, proxies, expressions, nested sources, masks, fields,
shutter and blend reads, unknown effects, persistent reuse and hardware.
Only a completed full picture from this job and packing can cross into the
next contiguous movie batch. Share no reference between GOP passes. Leave
codec submissions, random access, timestamps, audio and progress alone.

## Bounds, risks and kill criteria

Bound a pass to 64 requests plus one previous movie sample, 16 layers,
256 keys per admitted animated property and 256 shape nodes per layer at
depth at most 8. Retain only the existing movie tail between batches.
Equality work can grow quadratically inside that fixed window. Extra planning
or full draws in place of cheap patches can lose on dense motion. A miss
leaves ordinary processing available. No daemon or cross-job state is needed.

Later compare every packed plane against independent uncached full renders
and check decoded output, random access, counts, timing and audio. Include
sparse and reordered requests, short tails, trims, pulses, cancellations,
shared caches, packer changes and dense motion. Kill a rule on one wrong pixel,
stale carry, missed read, discontinuity or incorrect completion. Reject the lane
below 20% coverage on titles, cards and UI, counting refusals in the denominator,
or without a repeatable cold end-to-end gain over ordinary holds and patches.
No builds, tests, parity comparisons or performance measurements were run here.
