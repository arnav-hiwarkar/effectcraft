# Content-addressed actions for closed groups

## Hypothesis

The export cache already matches groups across edits. On an indexed cache,
the planner walks every candidate frame. When it has to make a group, the
writer walks those frames again to name the result. For a fixed renderer
and an immutable, file-free group we can keep the action address from
planning and remove the second walk. For N frames and M newly encoded
eligible frames this changes N + M frame key evaluations to N for that
renderer. A completely empty cache still skips planning. An all-hit job
has no second walk to save. These are work counts, with no measured speedup.

Use the renderer's cross-edit frame keys as leaves, including both ordered
field samples when applicable. Hash the ordered sequence and exact count
into a group content node. Bind it to a versioned independent-encode
action with the stream identity, renderer, effective key interval and
packet multiplicity. The stream already names the build, normalized video
module, codec configuration, grid, rate, field mode and background.
Position is irrelevant only on this independent path. Use the same address
for the disk probe and write, so old flat keys miss. This inherits the
cache's 128-bit content hash and source-stamp assumptions.

Accept only a complete aligned group or the exact final tail. One unknown
leaf makes that entire action unavailable. Bound planning by the existing
frame limit and retain at most 65,536 action slots per candidate renderer.
Larger plans can still address groups without retaining a table. Discard
the losing renderer's plan. Never choose an Auto renderer on zero hits.
Keep no tiles, packet bodies or positive validation results in this table.

## Counterexamples

* Cache five black then five white AVC frames, then the reverse. Taking
  the two black halves invents a cut in an all-black movie. Even a fixed
  key interval can carry bitrate debt across a keyframe. Leave variable
  cuts, placed groups and strict whole histories (including spill) alone.
* Two loops may agree at their endpoints while an interior title, a
  second field or shutter samples across the seam differ. A shared source
  decoder or a repeated source index proves nothing about those samples.
  Keep the complete render closure and its conservative temporal fallback.
* A LUT can change between planning and capture. The frame walk itself
  reads file stamps. Exclude projects with enabled effects from address
  memoization and require complete, empty render read lists, a sound job,
  matching compositor and unchanged drop generation. Otherwise derive the
  write address from the actual group again. A matching address never
  excuses the header check, bounded packet read, embedded key, checksum,
  source validation or the writer's normal admission and mutation guards.

## Kill criteria for later verification

Reject the change on any stale hit, unknown closure hit, wrong tail, mixed
continuous history, changed decoded picture, bad seek, timing or audio
difference against fresh independent output. Change one interior input,
swap frames, change renderer, rate, profile, alpha, field order or interval,
and replace a source or reload footage between plan, capture and replay.
Include a missing or damaged middle entry, cancellation and an unresolved
renderer. Exercise one-frame groups, short tails and both sides of the
table bound. Require the same accepted groups as the baseline after warming
each version separately.

Count frame walks on cold, unchanged, edited and unrelated-cache jobs.
Reject the optimization if eligible misses still pay for the second walk,
if the table exceeds its bound or if cold export overhead exceeds 2%.
Measure complete exports over at least ten scene classes including moving
titles, footage, effects, 4K, alpha, deep colour and odd dimensions. Report
per-scene results, geometric mean, worst slowdown and peak memory. No
throughput or hit-rate improvement has been established.
