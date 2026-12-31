# X6 · H28 · GPU effect placement

For one cold export, start a fresh process with `EFFECTCRAFT_GPU_PLACEMENT=1`
and `RUST_LOG=effectcraft_gpu=debug`. Read “GPU placement so far” at export
end alongside the transfer and packed movie counters. The default is off.
`GpuContext::placement_stats()` returns `None` when disabled. When enabled
the snapshot covers everyone sharing that context. Use an exclusive context
and subtract snapshots after draining work for a job-specific count.

Each finished GPU effect stack contributes one outcome. A resident stack
accepted GPU steps without a synchronous texture read on its encoder. Empty
stacks, stacks returning a texture after a read, and declined stacks are
separate. A short GPU run can keep its prefix and finish via CPU callbacks.
Multiple callbacks can share a download. A kernel can also read pixels for
analysis with no CPU callback. Read bytes include unsuccessful attempts and
are already in the transfer totals. The canvas counters count attempts to
cross to the CPU for 3D, adjustment or HDR, even if the download fails.

Particle simulation runs on a separate encoder. `particle_state_copies` and
`particle_state_bytes` count submitted GPU-to-host buffer copies before map
completion, including every birth, even dead particles. They are separate
from texture transfer totals. A deferred replay reuses the copy.
`particle_declines` counts simulation calls returning no result, including
invalid producer histories and failed reads. A failed read can therefore
contribute to both counts. An empty successful result is not a decline.

These are placement observations. They exclude CPU-origin chains, work on
other encoders within a stack, and final delivery. A resident stack alone
cannot establish full-frame residency or a hardware encode.

## Cold evidence gate

Compare fresh processes with empty application and output caches, same
adapter, inputs, worker budget, render and encoding choices, through drain
and file close. Pair off/on in five ABBA blocks. Reject changed pixels,
planes, routing or errors, or over 2% wall overhead. Recheck uninstrumented.
For an intervention speeding up exposed wall fraction *f* by *s*, the
modelled whole-export ratio is `1 / (1 - f + f/s)`. Even eliminating all
of that work requires at least 80% exposed share for 5×. Transfer bytes
cannot establish that share. H28 packing needs at least 12% exposed
conversion, 1.10× whole export, exact planes and at most 16 logical B/px.
See the [physical-device protocol](factory/c-memory-gpu.md).

## H57 · Classic 3D overlap trial

A full background can touch 32 separated cards even when only two planes
cover any one pixel. With tracing alone, `classic_over_limit` counts runs
the original bound sends to the CPU. For the trial set
`EFFECTCRAFT_GPU_CLASSIC_OVERLAP=1` before device creation. This also turns
on placement tracing. Both flags default off.

Only those rejected runs get a second check. `classic_within_limit` counts
runs proved to fit the shader's 32 fragments per pixel. True overflow,
more than 1,024 drawn planes, a viewport dimension above 2²⁴ or failed
scratch reservation keep the CPU fallback. `classic_dispatched` counts the
subset reaching GPU dispatch after the remaining checks, including atlas
packing. Compare with `canvas_3d` and transfer totals after drain. Dispatch
does not guarantee frame completion.

Compare trace-only and trial on the same moving cards and on a stack with
33 planes sharing one pixel. Check the uninstrumented default separately.
Require matching output, at least two real scenes avoiding CPU fallback
and at least 10% lower whole export time before promotion. Reject any
undercount, memory regression or more than 2% slowdown on dense controls.

## H57 · Automatic colour correction on direct uploads

Set `EFFECTCRAFT_GPU_AUTO_GRADE_INPUT=1` before creating the device to let
a leading Auto Levels, Auto Contrast, Auto Color or Shadow/Highlight use
the exact CPU pixels just uploaded for the layer. Shadow/Highlight only
participates on ordinary draws. Clipping still reads the adjusted texture
once, while automatic amounts alone need no intermediate download.
Isolated Shadow/Highlight keeps its existing path. The switch defaults
off and is independent of Equalize. Histogram analysis and temporal
sampling still run on the CPU. The layer buffer can stay live through
the first step.

Use `RUST_LOG=effectcraft_gpu=trace` to inspect the first effect, switch
and grid checks for direct upload candidates. Shared or unpacked footage
and devices that cannot wait bypass the trial. An earlier operation or
a changed grid keeps the existing download or isolated restart path.

Compare placement and transfers after drain with each switch separately.
Check Preserve Transparency, Invert first, expanded coverage and temporal
smoothing against the CPU reference. Apply the Equalize promotion gates
below to paired physical-device exports, including peak memory and size.

## H57 · Equalize layer input trial

Set `EFFECTCRAFT_GPU_EQUALIZE_INPUT=1` before device creation to let a
leading Equalize measure the original layer upload. The default is off.
The histogram still runs on the CPU. The trial avoids a synchronous read
or an isolated layer restart when the exact pixels are already available.
It holds a reference through the first step without copying the pixels.
Shared footage uploads, deferred devices, a changed grid or an earlier
effect keep the existing path.

With `EFFECTCRAFT_GPU_PLACEMENT=1`, compare resident, readback and declined
stacks and total transfers after drain. Check both ordinary layers and
Preserve Transparency. Put Invert first as a control. Require exact frames
and planes, no memory regression and at least 10% lower whole export time
on two real scenes before promotion. Reject any pixel change or more than
2% slowdown on controls.

## H57 · Resident HDR output trial

Set `EFFECTCRAFT_GPU_HDR_OUTPUT=1` before device creation to run Project
Settings ▸ HDR (Compand or Tone Map) on the device. The default is off.
Without it the finished float canvas is read back, mapped on the CPU and
uploaded again on every frame, 16 bytes per pixel each way. The trial adds
the curve to the `convert` kernel, between its matrix and its encode, so
the step takes one dispatch and the canvas stays resident. It applies to
projects with a working space, an HDR mode and a standard-range output.
Clip and HDR outputs never take this step.

With `EFFECTCRAFT_GPU_PLACEMENT=1`, `canvas_hdr` counts the round trips
that remain. On SwiftShader (software) the step alone was slower than the
round trip, so software adapters say nothing about the gain. Require frames
within the compositor's CPU tolerances on physical adapters and at least
10% lower whole export time on two real HDR scenes before promotion. Reject
any frame out of tolerance or a median slower than the round trip.

off and is independent of Equalize. Histogram analysis and temporal
sampling still run on the CPU. The layer buffer can stay live through
the first step.

Use `RUST_LOG=effectcraft_gpu=trace` to inspect the first effect, switch
and grid checks for direct upload candidates. Shared or unpacked footage
and devices that cannot wait bypass the trial. An earlier operation or
a changed grid keeps the existing download or isolated restart path.

Compare placement and transfers after drain with each switch separately.
Check Preserve Transparency, Invert first, expanded coverage and temporal
smoothing against the CPU reference. Apply the Equalize promotion gates
below to paired physical-device exports, including peak memory and size.

## H57 · Equalize layer input trial

Set `EFFECTCRAFT_GPU_EQUALIZE_INPUT=1` before device creation to let a
leading Equalize measure the original layer upload. The default is off.
The histogram still runs on the CPU. The trial avoids a synchronous read
or an isolated layer restart when the exact pixels are already available.
It holds a reference through the first step without copying the pixels.
Shared footage uploads, deferred devices, a changed grid or an earlier
effect keep the existing path.

With `EFFECTCRAFT_GPU_PLACEMENT=1`, compare resident, readback and declined
stacks and total transfers after drain. Check both ordinary layers and
Preserve Transparency. Put Invert first as a control. Require exact frames
and planes, no memory regression and at least 10% lower whole export time
on two real scenes before promotion. Reject any pixel change or more than
2% slowdown on controls.

## H57 · Resident HDR output trial

Set `EFFECTCRAFT_GPU_HDR_OUTPUT=1` before device creation to run Project
Settings ▸ HDR (Compand or Tone Map) on the device. The default is off.
Without it the finished float canvas is read back, mapped on the CPU and
uploaded again on every frame, 16 bytes per pixel each way. The trial adds
the curve to the `convert` kernel, between its matrix and its encode, so
the step takes one dispatch and the canvas stays resident. It applies to
projects with a working space, an HDR mode and a standard-range output.
Clip and HDR outputs never take this step.

With `EFFECTCRAFT_GPU_PLACEMENT=1`, `canvas_hdr` counts the round trips
that remain. On SwiftShader (software) the step alone was slower than the
round trip, so software adapters say nothing about the gain. Require frames
within the compositor's CPU tolerances on physical adapters and at least
10% lower whole export time on two real HDR scenes before promotion. Reject
any frame out of tolerance or a median slower than the round trip.


## Physical qualification cards

**HOLD at 4775587132.** These are proposed experiments for X2/X6. Keep
each trial off. A sparse export may win while still using CPU analysis.
Report that result as mixed. Track cropped preview latency separately.

### G0 · H57 · Account for a delivered frame first

Proof and GPU owners should capture one exclusive job with placement on
and `RUST_LOG=effectcraft_gpu=trace,effectcraft_damage=trace`. Also capture
the same job with diagnostics off. In [placement.rs](../../crates/gpu/src/placement.rs)
the sum of resident, empty, readback and declined stacks counts finished
attempts. Compare that sum with starts after drain. Keep failed attempts
and retries in cost totals. A short run can contribute both GPU steps and
CPU callbacks. Never infer downloads by counting either.

For the next diagnostic slice, join events by job, output frame, sample
tick, parent request, attempt and submission. Carry the parent across
auxiliary encoders. For each required picture operation record the actual
producer (GPU, CPU, mixed or unknown), inputs, completion and disposition
(delivered, reused, discarded or failed). Trace reused pixels to their
producer. Match against the evaluated dependency list, including masks,
analysis, temporal samples, colour, composite and pack. Missing provenance
stays unknown. Exercise a declined isolated stack followed by CPU restart
and two overlapping stacks with only one analysis read. Require complete
attribution without changing dispatch or adding more than 2% wall time.

Full GPU rendering requires a nonempty delivered graph, all picture work
on device, zero CPU picture work including retries and zero unknowns.
Leading Equalize still computes a host histogram. Record decoder output,
each upload, final surface or plane delivery and encoder import separately.
A packed host delivery rules out zero-copy. Leave encoder policy with the
encode owner. A forced Hardware refusal remains a refusal.

### G1 · H11 · Bound the destination without changing sampling

GPU preview owner, start with [roi_size](../../crates/gpu/src/walk.rs)
and the two `native_2d_roi_` tests. Compare the GPU region to CPU region
and the identical crop of a fresh full CPU frame. Sweep one-pixel borders,
odd extents, half scale with independent rounding, rotated blurred footage
and a moving source just outside the crop. Preserve source coordinates,
cache identity and the complete filter footprint. A source outside the
crop can still contribute. Unknown reach requires the full source.

Check refusal and CPU recovery for out-of-bounds and nonfinite requests,
3D, adjustment, matte, styles, active motion blur and unsupported blends.
Keep display and YUV whole-frame. Measure last edit to exact display,
including fallback, and report affected area and dispatches. Stop on any
seam, stale edge or changed pixel versus the same backend's full crop.
Require at least 10% lower wait on eligible edits and ≤2% full-view cost.

### G2 · H11/H19 · Prove coverage before dropping work

GPU damage owner, run a separate full-frame cached export. An explicit ROI
or active renderer profiler bypasses [damage::draw](../../crates/gpu/src/damage.rs).
Record eligible prefix length, exact holds, dirty tiles, packed groups,
bounding rectangle and actual submitted layer-tile draws. The existing
clear/solid/cover/drawn census classifies dirty tiles. A cover count alone
cannot show that any lower draw disappeared.

First shadow only the lower draws beneath a complete opaque top tile in
the admitted prefix. Require exact integer translation, supported sampling,
unit opacity and verified prepared alpha throughout the footprint. Keep
the top draw and original order. Never drop source evaluation on this
proof. Stop at the first unsupported layer. Reject partial coverage,
fractional edges, alpha holes, nonfinite samples, backdrop dependencies,
mattes and adjustments. Keep old and new footprints for move and erase.
On slot return compare with that slot's submitted history. Missing proof
means full replay. A cancelled attempt cannot advance history.

Run moving cards over a background, then punch a one-pixel hole, reorder,
erase, cancel, resume and return slots out of order. Diff every frame
against dense replay. Any missed change kills the trial. Keep cheap checks
only if fewer than two real scenes benefit or less than 10% of layer draws
can be removed. Require sparse geometric speedup ≥1.10× and bookkeeping
≤10% of gross saved time in addition to the whole-job gate below.

### G3 · H28 · Locate repeated reads before widening the queue

GPU and worker owners, label every transfer by direction, frame, resource
version, region, representation and consumer. Separate analysis, CPU
fallback, auxiliary work and final delivery. Record attempts, actual
copies, logical bytes, padded staging, map wait and completion. Reconcile
against context deltas and [packed delivery](../../crates/gpu/src/yuv.rs)
without summing overlapping counters. A refused read can cost a restart
with zero copied bytes. Count repeated synchronous reads of unchanged
pixels per frame and the worst burst, including failed submissions.

Use leading Equalize versus Invert then Equalize, adjacent CPU callbacks,
a resident chain and a slow movie sink. Require zero redundant reads on
the targeted case and no increase in other crossings or peak memory.
Hold one slot through cancellation and a late callback. Charge staging
and output until final release, bound outstanding bytes, preserve ordered
delivery and retire lost devices. Fail on double release, leaked credit,
stale planes or silent recovery. Stop H28 packing below 12% exposed
conversion time. Require ≤16 logical transfer bytes per output pixel
for the conversion path and exact planes. Report padding separately.

### Physical run and decision

1. Arnav and Eve coordinate a physical Mac, Fred the AnayPC. Record device
   ID, backend, driver, OS, power state, binary and input hashes, flags,
   cache state, budgets and output intent per run. Require physical adapter
   identity and a capture showing the expected dispatch and completion.
   Software adapters, unknown devices, zero matching tests and skips leave
   the row open. `EFFECTCRAFT_REQUIRE_GPU=1` alone checks initialization.
2. On each machine run the following from the repository with workspace
   TMPDIR and the serialized Cargo wrapper. Inspect each result and skip
   message. Repeat with one trial at a time in a fresh process.

   ```sh
   export EFFECTCRAFT_REQUIRE_GPU=1
   for filter in placement::tests native_2d_roi_ damage::tests yuv420_ring_reuses; do
     cargo test --locked -j1 -p effectcraft-gpu --lib "$filter" -- --nocapture --test-threads=1 || exit 1
   done
   ```

3. Keep fresh CPU, baseline GPU and candidate GPU outputs. Use the
   [GPU suite](../../crates/gpu/src/tests.rs) depth tolerance for CPU
   comparisons (8 bpc 1/255 + 1e-6, otherwise 1e-3). Reject nonfinite
   results and any excess. Require exact deterministic off/on pixels and
   packed planes, including alpha, odd edges, range and depth. Run the
   #267 checker and verify frame order, timestamps, audio and seeks.
   Inject loss and cancellation through drain. Require a counted fallback
   or clean failure, previous output intact on failure and correct retry.
4. Cross CPU/GPU rendering with Software and verified Hardware encoding.
   Run shipped Auto separately. Pair the same encoder, audio and settings
   on unique AVC High and HEVC Main 8-bit sequences of 30, 300 and 1,800
   frames. Include dense controls. Use ≥5 balanced ABBA/BAAB blocks per
   scene, fresh processes and empty application stores through publication
   and exit. Time without tracing. Retain declines and failed runs.
5. Report summed candidate/control wall ratio and project-clustered 95%
   interval, worst scene, route counts, output size, process-tree and
   device peaks. Require upper bounds ≤0.90 targeted and ≤1.02 dense,
   with no quality, size or memory regression. Hold missing rows. Revert
   the individual trial on wrong output, crash or unreproduced benefit.
