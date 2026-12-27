# H03 · exact inter prediction on cold CPU H.264 exports

This is an **unmeasured, opt-in experiment**. It changes neither the application
pin nor the default patch stack. In a private checkout of craft-libs
`a754ce614e68eaa6f767c8ede383085666f89264`, apply `craft-libs-all.patch`
and `h264-early.patch` on both sides. Apply [h264-inter-planes.patch](h264-inter-planes.patch)
only to the candidate. Use the same export-pair driver and settings for both.

The existing encoder tests four 8×8 luma regions and two chroma planes for
small residuals. An exact 16×16 luma match proves all four sums of squared
differences are zero. A matching chroma plane proves only its own sum is
zero. Short-circuit those reductions before testing the quantizer bounds.
Keep the original reconstruction, coefficient clearing, motion choices and
entropy coding. This covers P and B inter trials, including predictions
that match only in chroma. No new buffers, settings or dependencies.

Exact comparisons cost extra on noisy motion. A tiny difference at the end
of a plane can force both a full comparison and the original reduction.
Run the single-plane test in the patch and exercise moving material with
the [window screen](../bench/export-pair/README.md#cold-h264-demo-gate).
Check 8-bit and High 10 streams against their respective baselines before
considering broader use.

Use `--demo --repeat 5` on both runner and reducer for the full 300-frame
intro. Kill below 1.10× median paired export wall or on any changed file
or decoded frame. Hold on higher peak RSS. A stock vs bundled codec
comparison cannot establish the incremental gain of this patch.
