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

## Adding output texture to a clean master

For an AV1 MP4 file on Linux, choose a trusted, separately installed
`aomenc` and pin the executable. Replace `HEX` with its 64-digit SHA-256.

```
--format av1 --rate-control bitrate --bitrate 4000 --keyint 60
--video-helper aom-av1-luma-grain@sha256:HEX=/usr/bin/aomenc
```

Choose this only when the desired look is **new** grain across the final
picture, including titles. The render still runs every authored effect.
Existing grain stacks with this texture. For already noisy footage the
separate `svt-av1-grain8` experiment estimates noise and denoises pixels.
No recipe reads the descriptive record above or turns itself on.

The luma recipe uses the same realtime 8, one-pass CBR, zero-lag settings
as `aom-av1`. An original [grain table](https://docs.rs/av1-grain/latest/av1_grain/fn.parse_grain_table.html)
requests overlapping, uncorrelated luma noise, tapered near limited-range
black and white. One segment covers the movie. The encoder controls seed
progression. The renderer and encoder input stay clean if the source is
clean. Decoders that skip synthesis show the base picture.

The [software helper limits](opus-software.md) apply, including progressive
RGB, even 8-bit 4:2:0, Rec. 709 and a bitrate request. Each process needs a
writable temporary directory and access to its parent's open table through
Linux procfs. The file is unlinked before the table is written. The executable
pin does not cover dynamic libraries. Inspect `timing.encoder` for the actual
choice. A declined trial may fall back to an encoder without this texture.
Once input starts a failed encode aborts the export. The trial and movie
checks require sequence permission for grain. Per-frame synthesis and
player support require separate verification.

### Falsification

For an independent check, use the built Linux `grain_probe` example and
FFmpeg with libdav1d. Supply a decimal kbps target. The optional final
argument is a tightly packed 18-frame 640×360 I420 file at 30 fps with
midtones throughout. The default input is a moving two-tone edge.

```
python3 helpers/software/tests/luma_grain.py /path/to/grain_probe /usr/bin/aomenc HEX 4000
```

Compare three encodes at each target. First measure clean realtime 8.
Decode the synthesis stream twice, toggling grain. Transfer only the
display delta to the original source and encode that baked target with
plain realtime 8. This avoids baking base compression errors into the
reference. The reference depends on the candidate's noise pattern and
is specific to this experiment. It cannot establish perceptual parity
with an independently authored look.

Reject missing or frozen grain, changed chroma during synthesis, unexpected
grain in either control, missing frames and restart mismatches. Inspect
the RMS range for pumping, the clean and base errors for detail loss and
the displayed errors against the shared target. A small baked payload
may just mean the encoder destroyed the noise. Reject a 10× payload claim
if baked bytes divided by synthesis bytes is below ten, or if the intended
texture or structure is lost. Payload excludes MP4 overhead and audio.

For a speed claim, separately time cold exports through final publication
at matched output quality, including trial, render, conversion, mux and
drain. A 10× gain is impossible if unaffected work alone takes over 10%
of the original critical path. Measure short demo startup, sharp titles,
static cards, moving edges, clean and noisy footage, render-heavy effects
and full 4K independently. Treat alpha, Main10 and odd coded dimensions
as refusal controls. No whole-export speed or matched-quality savings
have been established.

## Estimating grain on a noisy shot

On Linux, use a separately installed, trusted `SvtAv1EncApp`. Replace
`HEX` with the executable's SHA-256. This changes displayed pixels and
encoded bytes. Leave it off to preserve the standard encoder selection.

```
--format av1 --rate-control bitrate --bitrate 4000 --keyint 60
--video-helper svt-av1-scene-grain@sha256:HEX=/usr/bin/SvtAv1EncApp
```

Use a single noisy shot with a representative first picture. The usual
progressive RGB, 8-bit limited Rec. 709, even-size and bitrate restrictions
apply. A synthetic level-8 trial establishes the encoder's grain signalling
capability. The live session waits for the first rendered luma plane. No
additional render or retained full picture is needed for the estimate.

The estimator samples up to 16 by 12 evenly spaced 8×8 blocks. Diagonal
differences of disjoint 2×2 cells cancel a planar ramp. For independent
equal-variance samples, dividing their mean squared diagonal difference by
four estimates noise variance. The estimator rejects clipped blocks, strong
gradients, directional detail, repeating patterns and inconsistent strengths.
A majority of all sampled locations must support the median level. Mapping
rounded luma deviation to a denoise level between 2 and 16 is experimental.

Weak evidence declines the live job before dispatch so the movie writer can
use its existing fallback. Once dispatch begins, errors remain terminal.
The level in `timing.encoder` after drain is a **requested** SVT control.
SVT denoises and fits the [per-picture AV1 noise model](https://github.com/AOMediaCodec/SVT-AV1/blob/main/Docs/Appendix-Film-Grain-Synthesis.md).
The denoising control stays fixed through cuts. Fine textures can be mistaken
for grain, and an opening slate can prevent selection for a noisy movie.
No changes are made to authored effects or either fixed grain recipe.

### Independent comparison

Use the built Linux probe and the same decoder as the clean-master test.
An optional last argument accepts the same 18-frame 640×360 I420 layout,
this time with a representative noisy opening. The default input adds
independent noise to the moving edge.

```
python3 helpers/software/tests/scene_grain.py /path/to/grain_probe /usr/bin/SvtAv1EncApp HEX 4000
```

Compare plain SVT, fixed level 8 and scene estimation at several bitrates.
The script requires clean-chart refusal, independent restart equivalence
and visible synthesis on the noisy candidate. Inspect active-frame counts
and RMS ranges for intermittency. A sequence flag alone does not establish
that grain was applied. The synthetic chart also reports base error against
the clean edge. Reject smearing, noise stacking, unstable texture or higher
bitrate at matched appearance. These diagnostics cannot establish visual
parity or whole-export speed.
