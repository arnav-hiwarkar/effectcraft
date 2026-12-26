# Authored grain in export

## Hypothesis

A receiver with the same effect implementation could reconstruct authored grain
from evaluated controls, instance identity and the exact layer clock. If the
effect can run at the same point in the same colour and compositing pipeline,
a future encoder could compress a clean plate. First collect the controls from
the export renderer and measure what a receiver can actually recover. Version 1
is descriptive metadata. The picture always retains its grain.

## Counterexample

A stretched layer has animated, tinted grain under a sharp title. Moving that
grain to the decoded frame changes the title edges, the time used for the seed,
and the colours seen by the grain blend. Even a perfect copy of the controls
cannot recover the original source pixels from the composite. Match Grain also
reads other pixels. A receiver storing metadata proves nothing about playback.
Never smooth the frame, bypass an effect, or add grain again on playback of a
version 1 picture. This protects text, edges and alpha even on receiver failure.

## Kill criteria

Reject a record if a control or sample time cannot be represented exactly.
Reject a removal path on any mismatch in replay, damage to text or edges, or
a visible difference in blinded comparison. Drop the compression experiment
if bitrate savings on the grain corpus fall below 10% BD-rate at equal VMAF,
including signalling costs. No savings or decoder support have been measured.

## Integration

Declare `pub mod grain;` in the export crate. For each requested picture in
output order, including reused frames, call
`grain::extract(&cx.renderer_on(on), cx.job, index)` with the job's selected
renderer after Render Settings overrides. Pass the result and an optional
receiver to `grain::deliver` and record the returned retention receipt in the
job log. Keep the receiver scoped to one output. Stage its records alongside
that output and discard them if export fails. Skip collection entirely when
metadata and receipts are not requested.

Only enabled Add Grain, Noise and Match Grain instances on visible top-level
layers are sampled. The record describes authored settings at field times,
not coverage, hidden matte inputs, nested compositions, shutter subsamples,
footage statistics or a replay program. No AV1 synthesis mapping is asserted.
An empty result says only that this scope has no matching instance.

## Version 1 wire format

One ASCII record per output index, at most 1 MiB including the last LF. Fields
use one space and lines end in LF. In the grammar below, angle brackets denote
values. Each sample owns the following effects until the next sample or end.
Each effect owns its following groups and parameters, in project tree order.

```text
ECGRAIN 1 retained <comp-id> <index> <ticks-per-second> <out-num> <out-den> <comp-num> <comp-den>
picture <coded-width> <coded-height> <render-scale> <comp-blur-allowed>
sample <frame|upper|lower> <comp-tick>
effect <layer-id> <stack-index> <effect-uid> <effect-id> <layer-tick> <seed> <adjustment> <layer-blur-switch>
group <path> <uid> <enabled>
param <path> <uid> <type> <components...>
end
```

Indices are zero-based. Disabled effects count towards stack indices. Integer
tokens are decimal. Ticks are signed. Rates are rational frames per second.
Progressive pictures have one sample. Woven pictures have two in dominance
order, even when pulldown repeats a tick. The seed is the effect UID's low 32
bits as passed to the effect. Authored seed and animation controls are separate
parameters. Render scale describes the renderer option, not a layer buffer.
Blur switches flag possible additional samples outside this record.

Paths join match IDs with `/` relative to the effect. Components contain ASCII
letters, digits or underscores. A scalar and the render scale use 16 lowercase
hex digits for the IEEE 754 binary64 bits. The types `vec2`, `vec3` and `rgba`
use two, three and four such values respectively. A `bool` and all switches use
`true` or `false`. An `enum` is a zero-based index. A `layer` is an ID or
`none`. Missing legacy controls stay absent. Expressions, ambiguous paths,
non-finite values, unsupported types and depth or size overflow prevent
delivery of the entire record.

A receiver accepts only a complete, understood record and returns the exact
stored text. A short write, stale record, unknown version, missing receiver
or error cannot yield `MetadataStored`. Even a matching acknowledgement says
nothing about whether a player can reproduce the effect.
