# Cold software transform experiment

Held for measurement. Neither stock builds nor the experimental stack
apply [this delta](cold-transforms.patch). In a private copy of the pinned
craft-libs tree at a754ce614e68eaa6f767c8ede383085666f89264, apply
craft-libs-all.patch first. The delta also applies after the full stack.
Keep the comparison stack identical on both sides. Use git apply with
`--include='crates/video/src/av1/*'` or `--include='crates/video/src/hevc/*'`
to evaluate either codec separately.

The HEVC shortcut applies to square 8, 16 and 32 DCTs only. For a constant
residual, non-DC basis sums are zero. The second forward shift divides
out the DC factor exactly. For inverse DC the extent scan already knows
all AC coefficients are zero. Preserve both rounding steps even for
negative coefficients. A single nonzero AC must still take the normal path.
The extra forward scan can cost time on nearly constant blocks.

AV1 counts padding for transform energy but excludes it from visible
distortion. Reuse that sum only for a fully visible block. The current
nonempty rate estimator costs at least 3 bits for EOB plus 2.5 for one
unit coefficient. If even perfect reconstruction ties or loses against
zero, the existing decision would clear all levels. Revisit the floor
when changing the estimator.

Run the codec unit tests including matrix equivalence and the scan floor.
Then use fresh export-pair processes on moving, dense, flat and odd-edge
scenes, matching all settings and alternating order for five pairs.
Require identical movie and decoded-frame hashes and no peak RSS increase.
Kill each shortcut below 1.15× median paired whole-process speedup on
moving or on any output difference. Profile separately with
[the cold diagnostic](../bench/export-pair/README.md#cold-hevc-and-av1-cpu-profile).
A hot function alone gives no evidence that its shortcut fires.
