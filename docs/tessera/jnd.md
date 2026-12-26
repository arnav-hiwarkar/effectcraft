# Bounded QP proposals

## Hypothesis

On textured backgrounds, high local luma variance and independently known grain
can hide a small increase in quantization. Known motion may add masking in a
continuous shot. Measure whether these proposals save bits at equal quality
across a mixed export corpus. All weights, limits and gains are unvalidated.
Only the analysis API produces a map. No production encoder consumes it.

## Counterexample

A tiny logo straddles two moving, grainy blocks on the first frame after a cut.
An average importance score can bury the logo. A viewer pausing on the cut sees
both the ringing and the loss of detail. Even a correct map can overspend if an
approximate graph rewrite and an affine reuse decision each spend a copy of the
same allowance.

Require complete evidence in coded coordinates for each 16 by 16 block, including
partial edge blocks. Any text, logo, face or unknown contribution vetoes the
whole block. Include the full support of effects, transforms and shutter samples.
Unclassified footage and nested content stay unknown. The caller owns coverage
and shot boundaries. Pixel statistics cannot establish semantic safety. No
motion credit on the cut or the next two frames, at startup, or with unknown
cut age. Spatial masking can still apply.

Use one mutable, non-cloneable ledger per export in output order. A unit is one
positive QP step on one block. Charge rewrites and affine errors up front using
conservative upper bounds rounded up into the same units, including every
affected block and repeated use. Decline approximations with unknown cost.
There is no calibrated conversion from sample error to perceptual loss here.
The sum bound is an accounting invariant, not a visual guarantee.

## Kill criteria for later validation

- Reject any protected-block increase, motion contribution inside the guard,
  budget overrun, or text-region regression. Inspect face and logo crops too.
- Disable temporal masking if blind identification exceeds 55% or paused or
  scrubbed frame quality drops.
- Drop the approach below 8% BD-rate savings at equal VMAF across demo, titles,
  cards, moving graphics, footage, heavy effects, 4K, alpha, 10-bit and odd
  sizes. Report per-scene results, geometric mean and worst regression. Record
  unsupported combinations separately. Compare decoded output against the
  same encoder with proposals disabled.

No measurements have been made. Backend-specific units, block aggregation,
rate control and decoded quality need validation before any encoder opt-in.

## API and limits

Create one `Budget::new` for the export. Use `charge` for bounded rewrites and
affine errors. Supply `None` when no positive cost is justified and skip that
approximation on refusal. Pass the same mutable budget to `propose` once per
output picture, with `Backend::Analysis`, its `FrameKey`, a packed `Frame420`,
the corresponding `Scene` and a per-frame spending limit. The owner determines
the split over time. The API cannot enforce a single owner across independent
calls to the constructor.

`FrameKey::grid` accepts up to 262,144 blocks. The generator reads 8-bit or
low-aligned 10-bit luma and checks plane lengths. It ignores chroma values.
`Class::from_layers` combines evaluated contributors by their most restrictive
cap and recognizes native text. The caller must supply logo and face tags,
grain variance, motion and viewing class. The module has no detector and cannot
verify a false background label or distinguish projects with identical keys.
Use default blocks for missing classifications. A short or mismatched scene
declines the whole picture. Motion needs three consecutive confirmed transitions
at unchanged geometry after startup, a cut, a gap or an unknown boundary.

The proposed increase ranges from zero to four steps. Integer prefix scaling
distributes a limited allowance in raster order. The sum of `QpMap::deltas()`
is exactly `QpMap::cost()`. No motion, grain or viewing adjustment overrides
the semantic cap. Software, helper and NVENC mappings decline as unvalidated.
VideoToolbox and unknown providers decline as unsupported. A declined proposal
changes neither the balance nor the previous accepted frame.
