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
  inter pictures, zero must be the motion predictor and the first searched
  candidate, with exact matches in all three reconstructed reference planes.
  It then wins at the minimum motion rate with zero error. The [AV1 prediction
  processes](https://aomediacodec.github.io/av1-spec/#dc-intra-prediction-process)
  define sample prediction. The cost and tie arguments depend on this
  encoder's search order and estimator.
* After an exact match, copy reconstruction samples, set decoded flags and
  clear block motion vectors. Skip blocks carry no coefficients. Continue
  through the original syntax writer and loop filter.
* For textured blocks, stop an intra mode when even the cheapest transform
  cannot improve the incumbent. After selecting luma, price the leaf with
  zero chroma distortion. Allow whole-block skip when luma has no levels.
  Otherwise charge at least one bit for each UV transform. Inter wins on
  ties. Restore the saved inter state on rejection.

## Differential check for a build-capable runner

Use [av1_partition_probe.rs](av1_partition_probe.rs) as an example in the
same codec crate for each revision, with AV1 encoding and threads enabled.
Compare the baseline alone, the first bound from EffectCraft `2c1a05f4f`,
and the current cumulative delta. Fix the toolchain, target, build profile
and worker count. Repeat with one and multiple workers. Run the codec's
unit tests too, including the differential leaf, chroma tie and rejection
cases in this patch.

Require successful completion, 40 case records on stderr and byte-identical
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
search paths. The other 30 stress clipping, quantizer extremes, bitrate
control and reference changes. They do not establish real-project export
time, continuous UHD throughput, alpha-track support or independent decoder
conformance. A 10× gain remains unverified.
