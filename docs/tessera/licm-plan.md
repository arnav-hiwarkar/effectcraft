# Planning static effect inputs for a CPU export

**Unmeasured.** Strict native CPU exports automatically consider independent
masked solids with a static mask and only Gaussian or fast box blur effects.
Preparation trims transparent margins after masking, before the first blur,
using the same pixel grid as an ordinary render. Even when the first radius
animates, the mask can be shared. Placement and its shutter samples stay live.
Small solids are budgeted against their own dimensions even on a UHD canvas.
A visible fill may read a hidden track matte. Directly referenced masked blur
providers participate once, even if several fills use the same provider.
They remain outside the visible layer stack.

Set `EFFECTCRAFT_TESSERA_LICM=1` for the broader experiments below or
`EFFECTCRAFT_TESSERA_LICM=0` to disable all preparation. If that variable is
absent, an explicit `EFFECTCRAFT_TESSERA` setting has the same effect.
Per-frame timing jobs bypass preparation. No encoder, output format, transfer
function or precision setting changes.

## Where work disappears

A static masked card with a blur followed by an animated wipe has a different
finished layer key at each step. The ordinary layer cache can hold the result
but cannot share the blur across those keys. The export batch planner can
prepare the source, masks and static effects through the last operation before
the first animated or clock-driven effect. This is separate from adjustment
coverage, shared precomps and whole-picture holds.

The first eligible parallel batch supplies up to eight requested times,
including field times. Two distinct missing finished-layer keys justify
sharing a static input before live filters. Progressive movie batches plan before damage can cache these
layers. If Auto selects the CPU, the unmeasured remainder of that batch is
eligible after the choice. Only structural inspection establishes invariance. A keyframed blur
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

## Fixed blur under moving placement

When the entire local blur stack is fixed and only placement animates,
parallel workers can all miss the same cold layer key. For this case the
planner verifies equal ordinary content keys at two requested times. It
checks the memory and disk caches first and draws one complete masked
solid if needed. The actual filtered allocation must fit the remaining
allowance. A worker reads that ordinary cache entry directly and still
evaluates the live transform and shutter. No separate intermediate is
retained. Eviction returns to ordinary rendering. A serial batch or an
existing disk hit can erase any benefit from this early lookup.

## Static backgrounds under live layers

A second candidate is a bottom stack of independent, generated 2D artwork
ending in a costly spatial adjustment, with another layer above it. Inspect
up to 16 visible layers, stop on the first unknown dependency, and use the
ordinary compositor through the last eligible adjustment. At each hit,
check the exact visible sequence again. A layer entering below the blur
invalidates the proof even if all the sampled properties are constant.

Retain the adjusted canvas in blend space. An 8 bpc canvas can use a shared
byte surface only if every pixel round-trips exactly. At 3840 × 2160 this
holds 31.64 MiB instead of 126.56 MiB of pixel data. Planning still requires
space for the float image. A deferred byte consumer can composite foreground
warps over populated row pairs. Other consumers can materialize the canvas.

For eligible partial exports, prepare before the damage walk. When both
samples use the same byte artifact, bound changes in just the remaining
layers. Seed only the affected spans from the shared bytes. Preserve global
sampling and noise coordinates as the remaining warps draw into each span.
For colour conversion expand only the patch to float. For direct output pack
the patch in place. A small rectangle may still require copying the previous
encoded input picture. If eviction intervenes, draw the complete spatial
input before cropping. Test by patching an older frame and comparing it to
a full render, including the last row of an odd-sized image.

## Cost and falsification

There is one preparation pass, at most 256 layers and two attempts. Admission
uses the smaller of 160 MiB, one quarter of the layer budget and its remaining
space. Check the estimated canvas for general planning or the solid for masked blurs, then actual buffer capacity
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
| Moving | Solid placement can change. Moving shape placement, animated masks, parenting and instance overrides decline. Only eligible masked solid blurs allow shutter motion. |
| Footage | Decode and video layers remain live. A separate eligible overlay can still benefit. |
| Heavy effects | Radial blur or several costly static effects before a live tail are the strongest candidates. Animated first effects outside the masked blur case and plugins bypass. Static spatial adjustments beneath moving layers are candidates. |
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
