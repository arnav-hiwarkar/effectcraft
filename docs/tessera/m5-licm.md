# Job-local preparation of adjustment coverage

## Hypothesis and source finding

A feathered mask can stay fixed over moving footage or a keyframed grade.
At `017edb326`, `Renderer::draw_adjustment` rebuilds the white adjustment
solid, applies masks and warps the result into a fresh canvas image on each
draw outside the full-coverage shortcut. The processed layer cache cannot
hold the final adjustment because it depends on everything below it.
Keeping just the placed matte on first demand could avoid repeated path
rasterization, feathering, allocation and placement. The effect stack,
backdrop, opacity, blend and output rounding still run for each draw.
This is a source hypothesis with no execution or speed measurements.

## Counterexample and scope

Two instances of a precomp can override different fonts. An expression
can change just character two. Neither a layer ID nor a matching sample
at two times proves an invariant. Limit preparation to a generated white
adjustment solid under independent 2D placement in a strict CPU job.
Require static masks and static placement, including separated axes.
Exclude track mattes, parents, instance overrides, shutter motion, clipped
draws, ROI, deferred and incomplete work. Text, footage, precomps, paint,
LUTs, grain and other effects cannot supply this matte. Their existing
file, animation, blend-span, seed and per-character handling stays live.
A recorded matte with files, incomplete or unkeyed reads cannot be kept.

Bind the result to the job, immutable layer allocation, composition and
source geometry including pixel aspect, output dimensions, scale, effective
sampling and colour pipeline. The layer owns the warp seed. Weak allocation
identity disallows reuse after copy-on-write edits even with equal IDs.
There is no persistent key, viewer import or daemon dependency.

## Bounds, risk and kill criteria

Plan lazily without scanning the timeline. Consider at most 256 layer
positions and bounded flat transform and mask groups. Keep at most four
placed float images totaling at most 128 MiB and one quarter of the layer
budget, charged to that budget and released at job end. On doubt, contention
for space or exhausted limits, use the ordinary path. Parallel cold frames
can duplicate the initial draw. A large matte can compete with other layers
and a short job may never reuse it.

Compare cold and reused CPU output against ordinary rendering with animated
grades and backdrops, fractional placement, changing masks, project edits,
different jobs, cache pressure and deferred passes. Kill this rule on any
pixel difference, stale dependency, retained image beyond the budget or
job, or more than three seconds of planning for a ten-minute timeline
without fallback. Measure cold and warm cases separately before claiming
a win. No builds, checks or timings in this lane.

## Implementation and cases authored

The CPU adjustment draw asks for the matte only after the existing
full-coverage shortcut declines. A hit skips mask and transform evaluation
inside that preparation, including the placement warp. A miss records
the ordinary draw's reads and checks available space again before publishing.
The first four images that fit can stay until memory pressure, a budget
reduction, a purge or job teardown. This deliberately favors a bounded
set over cycling through every adjustment on a deep stack. The admission
walk allows 32 root children, 32 transform properties and 32 masks with
up to 32 flat properties each. A keyed adjustment opacity remains live.
Images use the original float storage, so a single UHD matte nearly fills
the absolute cap.

The authored cases exercise a changing grade, opacity and backdrop with
the placement counter, instance overrides, animated paths, a source aspect
edit without a layer edit, deferred work, job isolation, eviction during
use and a zero budget. These cases have not run. Expected benefit is
concentrated in repeatedly drawn masked grades. The largest risk is
displacing useful layer pixels for a matte that sees few hits.
