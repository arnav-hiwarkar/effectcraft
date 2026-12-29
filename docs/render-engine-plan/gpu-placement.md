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
