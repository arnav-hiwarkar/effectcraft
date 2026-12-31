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
