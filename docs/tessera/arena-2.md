# Arena 2 · Repeated closed HEVC groups in one cold export

## Hypothesis and finding

At `0b0298e95` the period path requires a whole-movie divisor. The
encoder's per-lane comparison already needs rendered planes. Neither
removes both later A groups from A B A C A. With a cold dictionary,
render, convert and encode A B together, replay A, make C at its own IDR
and replay A again. The proposed saving is two of five full groups. No
wall-time or memory result follows from that count. Earlier cold and
revision measurements in EXPORT-EVIDENCE.md used other paths and some
changed reconstructions.

## Scope and risks

Enable `EFFECTCRAFT_SPLICE_REPLAY=1` for a single native progressive,
strict CPU job with software HEVC Main, constant QP, no audio, accelerator,
hardware, kept or shared cache, or per-frame log. Keep the older
`EFFECTCRAFT_PERIOD_REPLAY=1` experiment separate. Require the same
restricted one to eight ordinary 2D solids with only combined Position
animated. Compare activation and every finite Position component bit at
each actual ordered output sample for every layer. Equal endpoints can
hide an interior edit. A shutter can read different preceding positions
on two visits to A. Refuse temporal inputs and fields.

Limit planning to 4,096 output frames and the dictionary to 256 fresh
frames. Charge the schedule, temporary comparisons and compressed packet
capacities under the existing 32 MiB job and 64 MiB process limits.
Only use previously completed whole groups in mux order. Require one
immediate slice per picture, leading IDR and zero composition offsets.
The software encoder resets references and picture order on IDR. Fixed
QP removes rate history. A sync flag alone cannot establish this.
Cap the scheduler and both render windows even on capture refusal.
Resume fresh at an aligned boundary on refusal or miss, make the partial
tail fresh and propagate write errors or cancellation through staging.
Splitting fresh runs may lose parallelism or change the render path.

## Falsifiers for later runs

* K=3, ABC | DEF | ABC | ABX | DEF | AB must skip exactly two groups
  given sufficient space. Observe six fewer submissions, conversions and
  draws on moving inputs. Also try A B A C A and a long shuffled suffix.
* Compare disabled and enabled packets, full decode, seeks from every
  copied IDR and across both seams, timestamps, colour, dimensions, sync,
  progress, final drain and destination preservation. Kill on any
  discrepancy. Try K=30 with a window of eight, parallel lanes, tiny
  budgets, cancellation during replay, nonzero span, rate override,
  interior or last-frame edits, second-layer activation and a short tail.
  Challenge bitrate, hardware, audio, blur and field refusals.
* Measure at least five alternating cold pairs per scene including proof,
  restarts, mux and finish. Record hits, misses, complete wall time and
  peak RSS. Reject promotion if only periodic inputs win, the shuffled
  workload fails to improve or no-hit controls regress by over 2%.

**INSUFFICIENT** evidence of equivalence or speed. **NOT DONE** build,
execution, independent decoding, seek, memory and timing measurements.
