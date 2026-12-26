# Tile certificates for CPU exports

## Hypothesis

On title cards with opaque rectangular artwork, a small scene walk may prove that whole tiles can be copied from one completed reference picture. The cheapest useful affine case is translation by whole pixels. Existing layer caching and the rasterizer's whole-shift path already save work here. Coverage, incremental savings and overhead are unmeasured.

## Counterexamples

* A translucent card carries its old backdrop. A pinned title above it can be copied twice. Even an opaque card can expose a strip that the old picture never saw. Require a single opaque owner of the entire destination and of the corresponding reference rectangle, in stack order.
* Equal fractional phases can still sample a neighbour. A clipped or capped layer can change sampling scale. A shape with composition-space effects can change its padding phase after a one-pixel move. Reject all of these, including an integer delta between fractional placements.
* Matching endpoint poses miss an intervening key or a different shutter trajectory. Inspect every output sample and exclude shutter, fields, frame blending and expressions.
* An automatic colour correction can use the whole image. A blur can read across a tile boundary. An unknown effect, unsupported parameter or missing input invalidates the walk, even outside the requested tile.
* Chroma subsampling, dithering, output transforms and codec state can break equality after compositing. This proof ends at the opaque CPU canvas. A matching hash alone proves nothing.

## Kill criteria

Before enabling reuse, compare every certified sample against independent full CPU renders, including randomized mutations, reverse motion, layer crossings, trims, intermediate keys, parameter changes, edge tiles and simultaneous jobs. Kill a rule on one false exact result, an understated bound, missed damage, a changed read or a stale reference. Count unknowns in the denominator. Proposed gates are at least 20% exact tile coverage on the title/card/UI corpus and at most 2% of export wall time spent certifying. Neither gate has been measured. Include copy, retention, contention and residual rendering in later end-to-end measurements.

## Proof and scope

Use one immutable job and one completed reference frame. A half-open range names output indices, sampled through the export plan. Each admitted solid is active throughout those samples, has normal blending, full opacity, square pixels and an uncapped unit-scale buffer. Its actual forward and inverse matrices must be exact translations. No rounding tolerance is used. For a destination rectangle D, the required source is D minus the owner's translation delta. Recheck visibility there. The owner and mapping must agree for every requested frame. A gap, crossing or partially covered tile falls back to rendering.

The effect rules use the instantiated registry groups and parameter values from the project. Tint and Tritone in `crates/effects/src/color_fx.rs` map straight RGB independently per pixel, preserve alpha and have zero spatial and temporal radius. The stack operates in solid-local coordinates. Only the final Tint amount may vary. In normalized RGB it mixes a fixed input c and fixed target t as c + (t − c)a. Both are in the unit interval before rounding, so the change per channel is bounded by |Δa|. Allow two additional 8-bit code steps for quantization and float rounding, and cap at the full channel range. Take the largest bound over all requested samples. Any changed amount gives an advisory bound only, even if quantization happens to erase the difference.

Damage covers both old and new footprints for every move or changed amount. Widen once per downstream support radius, falling back to the whole frame for unknown support or invalid arithmetic. A damage bound alone does not authorize a tile copy.

## Calling the certifier

The lead adds `pub mod cert` to the export crate. Prepare `Certifier::new(job, reference, start..end)` once and call `tile(destination)` for each half-open canvas rectangle. For example, a card moving from x = 20 to x = 28 maps destination [40, 56) back to [32, 48) on the reference row. A title covering any part of that source prevents the copy.

* Use `exact_source(frame)` on a certificate for an in-range copy from `reference()`. A missing result requires rendering. Keep the original reference immutable, including for overlapping source and destination rectangles. Discard proofs when the job ends or a render is partial, failed or cancelled.
* `support()` describes the comparison rectangle even for `Kind::Bounded`. The advisory epsilon is in normalized 8-bit RGB. `closure()` is a job-local 128-bit lookup hint over the colour pipeline, sampled times, ordered layer inputs, effects, evaluated footprints and tile mapping. Equality is decided structurally.
* On failed preparation use `Damage::Whole`. Otherwise `damage()` bounds all changes against the reference. Pass it to `widen_damage` with canvas size and a known spatial radius, or `None` for unknown support. Separate conversion and codec rules still apply.

The walk caps the request at 64 target samples, 16 layers, 8 effects per layer and 256 keys per animated property. Each layer stores one reference rectangle, one bounding rectangle over all target samples and the worst change bound. This can reject a tile between two positions that a moving occluder jumped over. A singleton interval gives the most precise motion result. No writer or cache consumes these proofs yet.
