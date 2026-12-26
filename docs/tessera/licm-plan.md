# Planning static effect inputs for a CPU export

**Opt-in, unmeasured.** Set `EFFECTCRAFT_TESSERA_LICM=1` for a strict native
CPU export. Per-frame timing jobs bypass preparation. No encoder, output
format, transfer function or precision setting changes.

## Where work disappears

A static masked card with a blur followed by an animated wipe has a different
finished layer key at each step. The ordinary layer cache can hold the result
but cannot share the blur across those keys. The export batch planner can
prepare the source, masks and static effects through the last operation before
the first animated or clock-driven effect. This is separate from adjustment
coverage, shared precomps and whole-picture holds.

The first eligible parallel batch supplies two requested times, including
field times. They predict whether both demands will miss the finished-layer
cache. Only structural inspection establishes invariance. A keyframed blur
with identical values at the first two times could move at the third.

The renderer uses its ordinary layer-input draw in effect space. The complete
stack still determines initial coverage. A job-specific address combines the
input content key, coverage policy and job number. Each hit requires the same
immutable composition and layer allocations, matching solid data outside the
composition, the same colour pipeline and rendering options, and the original
buffer allocation in the cache. A weak handle cannot pin the pixels. The
intermediate stays in memory and is forgotten on job teardown. Only inputs
with complete, empty file logs qualify. The finished layer keeps its ordinary
key and read accounting.

Each worker takes a mutable copy, resumes at the original effect index without
covering twice, and rebases the result once. Source placement for a shape has
already happened. A solid's transform can still move after effects. The
closed effect list excludes operators that need the original source, change
initial coverage by parameter, depend on another layer or evaluate external
code. A clock-driven noise effect remains in the live tail.

## Cost and falsification

There is one preparation pass, at most 256 layers and two attempts. Admission
uses the smaller of 160 MiB, one quarter of the layer budget and its remaining
space. Check the estimated canvas before drawing and actual buffer capacity
after drawing. Stop considering further candidates after 100 ms. This is a
soft limit between candidates. A running draw can take longer, and temporary
effect allocations can exceed the retention cap. A failed admission, concurrent
batch, missing artifact, partial render or eviction uses normal rendering.
There is no waiting or speculative retry after eviction.

For N distinct finished-layer misses, let P be the cost of source through
prefix, C the copy cost and H preparation overhead excluding the first draw.
The work saved is approximately (N − 1)P − NC − H. It can be negative for
cheap effects, a warm disk cache, narrow windows or early eviction. Parallel
overlap, queueing and encode time determine the wall-clock result. A tenfold
whole-export win would require removing over 90% of baseline elapsed time
after all added costs. No such result has been measured.

| Regime | Prediction and counterexample |
| --- | --- |
| Demo / mixed scenes | Only eligible generated overlays benefit. Measure total elapsed time including planning. |
| Title / cards | Static bundled text or shapes with a heavy blur and live wipe or grade are candidates. A fully held title already shares its final picture. |
| Moving | Solid placement can change. Moving shape placement, animated masks, parenting, shutter motion and instance overrides decline. |
| Footage | Decode and video layers remain live. A separate eligible overlay can still benefit. |
| Heavy effects | Radial blur or several costly static effects before a live tail are the strongest candidates. Animated first effects, plugins and adjustments bypass. |
| 4K | A UHD float RGBA copy is about 127 MiB before margins. Padding, memory bandwidth and cache pressure can erase the gain. |
| Alpha / odd sizes | Preserve float premultiplied pixels and offsets. Compare complete images, including translucent edges. |
| 10-bit | Quantization stays at project depth through effects. Compare deep pixels and final packed planes separately. No conversion or codec speedup is assumed. |

The authored renderer tests cover odd dimensions, alpha at 8/16/32 bpc,
animated wipe, clock-driven noise, late blur animation, dynamic Fill coverage,
source edits, instance overrides, eviction, admission refusal and reduced
resolution shape placement. They have not run. Reject on any stale or
different pixel, unbounded preparation retries or failure to resume ordinary
rendering. Before enabling by default, compare cold and warm runs separately
with the same backend, settings and inputs. Report per-scene elapsed time,
geometric mean, worst regression, first-frame delay, peak memory and decoded
output parity, including odd sizes and deep delivery.
