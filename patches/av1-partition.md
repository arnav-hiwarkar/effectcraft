# AV1 partition search experiment

[av1-partition.patch](av1-partition.patch) is a cumulative delta for the
software encoder. Apply it once **after** [craft-libs-all.patch](craft-libs-all.patch)
on a private copy of the pinned source at
`a754ce614e68eaa6f767c8ede383085666f89264`. The baseline must include the
wavefront implementation and shared parallel helpers. Replace any earlier
version of the partition delta before applying this one. The app still uses
the unmodified dependency pin. No helper, preset, or default app path changes.

## Why a branch can stop

* A visible quadrant must eventually reach a coded leaf. In the current
  estimator the cheapest intra leaf pays 3 mode bits, 2 chroma bits, 1 skip
  bit and 1 NONE bit. Inter can reach 3.5 bits with zero motion. The price
  of distortion and any extra syntax is nonnegative. A legal optional split
  pays another 2 bits and has four visible origins. At or below this floor
  NONE wins, even before taking a reconstruction snapshot. Reserve the same
  minimum for unvisited siblings when passing down the remaining budget.
  A forced edge split can contain missing quadrants, so omit the reserve
  there. Keep the baseline rounding allowance when subtracting child costs.
* A fully visible legal leaf can attain the floor before searching modes.
  For keys, require each plane to be constant and all available reconstructed
  DC edges to equal that value. With neither edge, require the bit-depth
  midpoint. DC wins both the shortlisting and transform decisions. For
  inter pictures, require the predicted motion vector to give exact matches
  in all three reconstructed reference planes. Only even-pixel translations
  keep both 4:2:0 chroma planes at integer phase. Reject any extrapolation.
  The predictor then wins at the minimum motion rate with zero error. A
  nonzero vector still costs five estimated bits including skip and NONE,
  below the sixteen-bit minimum for a split. The [AV1 prediction
  processes](https://aomediacodec.github.io/av1-spec/#dc-intra-prediction-process)
  define sample prediction. The cost and tie arguments depend on this
  encoder's search order and estimator.
* After an exact match, copy reconstruction samples, set decoded flags and
  publish the winning motion vector. Skip blocks carry no coefficients. Continue
  through the original syntax writer and loop filter.
* For textured blocks, stop an intra mode when even the cheapest transform
  cannot improve the incumbent. After selecting luma, price the leaf with
  zero chroma distortion. Allow whole-block skip when luma has no levels.
  Otherwise charge at least one bit for each UV transform. Inter wins on
  ties. Restore the saved inter state on rejection.

## Repeated key-picture regions

For a complete 64×64 root, look back up to four columns in the same row.
Require equality of every input sample, reconstructed top row, left column
and top-left corner on Y, U and V. Never use the first column as a donor.
The seven current modes consume only those immediate edges. The first leaf
then sees identical inputs. By induction, reconstructed edges inside both
trees agree for later leaves as well. A new mode consuming extended edges
would require a new proof. Never share across pictures, Q trials or rows.

A match reuses a tree by index and copies reconstructed samples. The
wavefront still publishes its bottom edge. Each column runs the ordinary
syntax writer with live neighbour state and adapted probabilities. An
unmatched column pays for the attempted comparisons. A late mismatch can
be more expensive than an immediate one.

## Motion candidates

The vector predictor costs one estimated bit. When it is an integer
vector, any other integer vector costs at least 4.5 bits. Regardless of
phase, any other vector costs at least 2.5 bits. These limits use the same component
estimator as the search. Once the actual predictor leads, use the lower
limit to end both searches or the higher one to omit only the integer
diamond. Costs include nonnegative luma SAD and ties retain the incumbent.
An integer seed rounded from a fractional predictor cannot use this rule.

## Differential check for a build-capable runner

Use [av1_partition_probe.rs](av1_partition_probe.rs) as an example in the
same codec crate for each revision, with AV1 encoding and threads enabled.
Use the same probe source for the baseline alone, the first bound from
EffectCraft `2c1a05f4f`, `a67ec9ab9` before row replay and the current delta.
Fix the toolchain, target, build profile and worker count. Repeat with one and multiple workers. Run the codec's
unit tests too, including the differential leaf, chroma tie and rejection
cases in this patch.

Require successful completion, 44 case records on stderr and byte-identical
stdout across revisions and worker counts. Each output frame contains its
key flag, little-endian 64-bit packet length, packet bytes and visible
reconstruction in Y, U, V order as little-endian 16-bit samples. Timing is
nanoseconds spent in encode calls only. Alternate revision order, report
per-scene median ratios, geometric mean and worst scene. Check CPU cost on
dense footage, where a failed equality scan adds work.

The first ten cases are original synthetic scene probes. Title bars,
flat cards with chroma-only edits, a moving shape, an animation proxy,
a textured footage proxy, noise, a grayscale matte, 10-bit low-bit
variation, odd dimensions and a single UHD key picture cover different
search paths. The next 30 stress clipping, quantizer extremes, bitrate
control and reference changes. The last four add repeated bands with a
late V-only change and a two-pixel pan at both depths. They do not
establish real-project export time, continuous UHD throughput, alpha-track support or independent decoder
conformance. A 10× gain remains unverified.
