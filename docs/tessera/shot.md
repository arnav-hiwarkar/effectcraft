# Allocate video bits and encode time across shots

## Hypothesis

At a fixed video size and encode-time budget, spending an extra bit or microsecond where it removes more distortion should beat a uniform setting on mixed material. All gains are unmeasured. A caller can supply a census model for a first pass, then replace its estimates with predictions informed by probe encodes. Use the same additive distortion metric and weighting for every shot. A probe on a representative group still only predicts the rest of the shot.

Use the compiled output frame count. Supply strictly increasing interior cuts in output picture indices and a separate, complete list of proposed GOP ends with individual bit ceilings. Each shot must contain whole groups. Refuse a cut through a group instead of silently inserting a key picture, shifting the cut or splitting a cap. This restriction applies to this model only. A caller without a compatible partition should keep its normal export path.

Each alternative describes one setting for a whole shot, with a bit estimate for **each** group, a total encode time and a total distortion. Reserve audio, mux, probe and other overhead outside the video budget. Sum serial encode work in microseconds. This model cannot predict parallel wall time. Replan with a revised budget or curves when new measurements arrive.

Find the least total estimated distortion under both global limits and every local cap. A discrete Pareto frontier retains choices that a single price per bit could miss. For the same remaining shots a prefix using no more bits, time or distortion can replace a dominated prefix. This relies on the supplied estimates being additive and independent of earlier choices. Break ties by fewer bits, then less time, then stable input traversal. Bound search work and storage. Refuse exhausted searches separately from proven infeasibility.

## Calling the planner

Use `ShotLayout::new(&export, &cuts, &caps)` for H.264, HEVC, AV1 or WebM. For example, ten output frames with a cut at 6 and GOP ends 4, 6 and 10 give two shots. Every alternative for the first shot must estimate two group payloads. Every alternative for the second must estimate one. Use `layout.shots()` to build the curves in order, then `layout.allocate(&curves, budget)`. Keep the caps and curves alive while reading the selected points. The caller owns the mapping from preset and quantizer codes to a supported backend setting.

The implementation allows 65,536 groups, 65,536 feasible candidates per layer before pruning, 262,144 retained states across layers, 4,194,304 group estimates and 4,194,304 candidate extensions. A larger search returns `ShotError::LimitExceeded`. An empty feasible frontier returns `ShotError::Infeasible`. After an actual encode, `plan.assess(&observed_groups, encode_us)` compares complete observations with the original limits without changing the predictions.

## Failure modes

A low shot average can hide one over-budget GOP. Reject that alternative even if the other groups have slack. A model can also be wrong. Compare actual ordered group boundaries, payload bits and elapsed encode work separately after encoding. Missing observations are unknown. An actual overrun must remain visible even when all estimates fit.

Two clean histories A followed by B and B followed by A can supply every picture for A followed by A while inventing a sync point at their join. Extending an old terminal group can also change earlier picture order. Neither independent group ceilings nor successful decoding establishes rate-controller state, VBV/HRD continuity, reference closure, timestamps or safe packet reuse. Keep continuous rated exports on one verified history or a fresh encode from zero. The allocation never grants permission to splice, reset an encoder, replace packets or publish an output.

## Kill criteria for later evaluation

* Compare small discrete curves against exhaustive enumeration, including ties, irregular tails, incompatible cuts, correlated bit/time tradeoffs and near-overflow sums. Reject any false feasible answer, missed optimum within search limits or nondeterministic choice.
* Compare against uniform settings across at least ten scene classes including text, moving footage, gradients, 4K, alpha, odd dimensions and deep colour. Report per-scene results, geometric mean rate ratio and worst regression. Drop the quality claim below 0.3 dB at equal size or below 5% BD-rate savings at equal quality. Drop probing above 3% of export time.
* Reject an execution policy on any independently observed cap violation, invalid decode, seek, timing or buffer failure. Exercise disappearing cuts and extension of a previous end. A future deadline scheduler needs independent playable-output checks at every refinement and measured deadline errors within 10%. The allocator alone provides neither guarantee.

## Guarding uniform HEVC forecasts

Use `HevcGuard::new(&export, &cuts, &caps)` for constant-quality HEVC only.
Supply each coded `Frame420` and its complete [scene evidence](jnd.md) in
output order through `observe`. Use coded dimensions after even cropping
and the actual storage depth. Unknown, protected or smooth blocks veto a
QP increase across their entire shot. A cut or an unknown boundary resets
motion credit. A veto skips further variance calculations in that shot,
while plane lengths, block coverage and all low-aligned 10-bit codes still
need to pass validation.

Use `observe_hold` only when producing a known run of identical coded inputs
with identical block, viewing and boundary evidence. Supply the first index
and exact count. Split at every evidence change and shot boundary. The
first sample gives the minimum allowance because motion credit can only
stay constant or rise within this run. Even a late classification change
requires a separate observation. Caller-supplied evidence cannot establish
identity by itself.

Call `guard.allocate(&curves, video_budget, &mut ledger)` after the final
picture. Alternatives use HEVC QP 0 through 51 and preset zero. Each step
above the output module's configured base QP costs one unit per 16×16
block per output picture, including clipped edges and all repetitions.
Decreases earn no refund. Charge any other approximation first. Successful
whole-movie allocation excludes per-picture maps and a second allocation
on the same ledger, even for zero spend. Failure leaves the ledger intact.
The solver orders ties by bits, encode time, then spend before input order.

If all individual winners fit together, their sum is optimal and the
allocator skips the search. Otherwise a prefix can dominate another only
if it also spent no more of the shared allowance. Ranked continuous movie
forecasts have just one point per shot and check costs directly.

These predictions cannot establish a visibility threshold, force QP
changes in an encoder, authorize a controller reset or certify a seam.
No measured encode speed or quality gain is claimed.
