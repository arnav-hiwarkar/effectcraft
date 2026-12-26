# When can one block bypass search?

## Hypothesis

On a sparse picture, checking one proposed integer translation against borrowed
8-bit 4:2:0 rows may cost less than repeating mode search. Require an exact
certificate and a matching prior for this block, picture, reference generation
and displacement. Compare the current source with both the displaced reference
source and the encoder's actual prediction, including U and V. For an unweighted
integer copy the encoder may expose its filtered reconstruction directly.
Bound the work to one complete block of at most 64 by 64 with no frame history
or allocation in the gate. Leave all coding decisions with the encoder.

## How it can fail

The H.264 experiment found a skip at QP 3 that did not transfer to QP 5.
In the VP9 and AV1 experiments a second filter pass could improve a stationary
edge. Even matching independent decodes left quality or size regressions.
Equal input, a previous skip and stable reconstruction each fall short of
proving the current partition, predictor, filter and rate decisions.

Only the encoder knows the live reference, inferred motion, neighbours,
quantizer, contexts and filter obligations. It must independently approve this
specific mode in the current state and retain normal reconstruction and
bookkeeping. Reject missing evidence, cuts, global effects, cross-epoch reuse,
incomplete or misaligned blocks and unsupported modes including alpha and
deep input. A refusal before commitment returns to ordinary search. A failure
after possible commitment must propagate to avoid coding a block twice.

## Kill criteria

Before enabling any backend, compare every reconstructed plane with an
independent decode through long GOPs, cuts, flushes, reference replacement,
changing quantizers and moving edges. Exercise chroma-only changes, signed
offsets, padding, short rows, stale claims, refusal and partial write errors.
One drift, unauthorized skip or duplicate submission kills that backend.
Require actual accepted blocks and a stock control with no gate overhead.
Reject a loss above 0.05 dB mean or 0.2 dB worst picture on any plane, size
growth above 1%, or a moving-scene slowdown above 1%. Drop the optimization
below 1.5× still/sparse encode speed or 1.05× broad geometric mean with at most
+1% BD-rate. Measure whole exports separately. No gain is established here.

## Integration boundary

The export crate needs `pub mod skip;` in its root. This change supplies a
callable block adapter only. No current writer or codec calls it.

Implement `skip::Encoder` at a live encoder coding position. Pass
`skip::submit(&mut encoder, certificate, prior, &mut receipt)` two optional
`Claim` values derived independently from a valid exact proof and a motion
prior. The caller owns proof validity and effect classification. The encoder
owns the active picture and reference identities, source rows, predictor,
mode approval and commitment. Never construct its live claim by echoing a
proposal. If any required state is unavailable, return no evidence.

Use `Frame::packed` for exported 8-bit planes or `Frame::new` for strided
views. Use complete aligned squares of side 8, 16, 32 or 64. Add the signed
luma displacement to the current origin to find the older reference block.
Only even displacements preserve whole chroma cells. A reconstructed frame
uses that displaced origin. A block predictor already includes the motion
and starts at its own origin. Two comparisons read at most 12,288 sample
pairs. The encoder must supply the reference source for the same live slot.

`candidate` allows read-only inspection. Submission repeats validation and
records exact matches in `Receipt::candidates`, successful commits in
`injected`, ordinary search attempts by `fallbacks(reason)` and failed
operations in `errors`. A refused candidate counts as both a match and a
fallback. Search errors count as both a fallback and an error.
