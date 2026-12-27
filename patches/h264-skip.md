# Cold intro H.264 skip experiment

Off by default. Neither the pinned dependency nor the experimental builder's
stack changes. Use a private copy of craft-libs at
`a754ce614e68eaa6f767c8ede383085666f89264` with `craft-libs-all.patch` and
`h264-early.patch` on both sides. Apply [h264-skip.patch](h264-skip.patch)
last on the candidate only. No new dependency or encoder setting.

* P skip already checks the sum of absolute luma differences. Only when
  that sum is zero and both chroma planes match can we omit residual
  coding. A fresh candidate starts with zero coded block pattern. The
  existing skip branch installs prediction samples and motion state.
* B direct still codes residuals and tests its skip threshold. Defer the
  transformed difference cost until a candidate needs comparison.
* Commit the winning candidate through its unique borrow. Avoid requiring
  a by-value move of the coefficient arrays. LLVM may already elide it.

## Why measure this slice

Historical four-core fork receipts, different experiments. Inspect with
`git show <commit>:results.txt`. None measures this patch.

* `9b915183b` (now-demo), median of three cold H.264 exports, base
  0.27.1 to fast 15.09 → 9.76 s (1.55×). PNG 9.94 → 6.63 s (1.50×).
* `47ca7eae9` (dirty-demo, H.264 all), 11.24 s, 3.76 cores.
  Sampled wall attribution was 55.3% encode, 23.5% draw, 7.6% other
  rendering, 3.9% RGB to YUV, 3.2% effects and 2.6% text/shape.
  PNG instead spent 42.8% drawing and 18.5% compressing.
* `3cc06745e` (callers-demo), 19,466 H.264 samples. SliceEnc accounted
  for 28.3% and SATD for 7.3%. Only some of either is removable.

Model assuming all other costs fixed, eliminating encoding entirely
would give 1 / (1 − 0.553) = 2.24× on the profiled run. Achieving 1.10×
needs 9.09% of total wall, or 16.44% of encoding. A 10× result from
1.55× needs 84.5% of remaining wall. CPU samples cannot establish
those savings. Do not multiply ratios from different builds.

Use the [paired full intro gate](../bench/export-pair/README.md#cold-h264-demo-gate).
Kill below 1.10×, reject byte changes or peak RSS growth. Check the
chroma-only regression test and dense moving input before promotion.
No benefit is assumed for iterative reuse, cuts-only, hardware or PNG.
