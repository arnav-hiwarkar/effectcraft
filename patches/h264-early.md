# Exact motion search experiment

Apply [h264-early.patch](h264-early.patch) **after** the H.264 hunks of
[craft-libs-all.patch](craft-libs-all.patch) on a private copy of
`a754ce614e68eaa6f767c8ede383085666f89264`. The same delta applies after
the complete baseline. The application still resolves its original pin.
There is no new dependency, preset change, hardware requirement or cache key.

The incumbent wins ties. Charge the candidate's signed motion-vector code
before fetching samples, including before quarter-pixel interpolation.
Reject on rate alone or as soon as that rate plus complete four-row strips
reaches the incumbent. Integer scoring uses SAD. Reset the bound when
switching to transformed differences (SATD). Both sums are nonnegative.
The one cross-metric exit is a seed at the minimum two-component rate.
Each signed code consumes at least one bit, so reaching that bound means
zero SAD, hence identical samples and zero SATD, including when rounding
ties several rates. An exact match **above** the rate floor is insufficient.

Dispatch on width once per candidate and specialize on the sample type at
compile time. Fixed arrays let LLVM use packed SAD without unsafe code or
runtime ISA assumptions. The row subtotal for 16 × 4 samples at 10 bits
fits in 16 bits. Whole blocks accumulate in 32 bits. Generic widths retain
the full reduction. The tests cover unequal strides, late differences,
ties, maxima and both 8- and 16-wide partitions.

Reject on any packet or metadata difference. Compare against the existing
early-exit patch alone, especially on noisy moving input where a partial
sum might rarely reject. A kernel speedup cannot establish a whole-export
speedup. The app's normal CI alone does not execute this patch.
