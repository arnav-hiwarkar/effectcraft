# Offline VT calibration at fractional cadence

**Hypothesis, unmeasured.** An offline average with a frame QP ceiling
may recover decoded software quality within 1.0–1.5× measured software
video sample bytes. Compare identical input planes and frame counts.
Reject a point on missing or changed property readback, fallback, a peak
violation, a missed average tolerance or a payload outside that interval.
Stop this approach if parity requires more than 1.5× or no point has
verified readback. No speed, quality or hardware result is claimed.

**Counterexample before editing.** At 15/2 fps, 16 pictures, 160,000
software video bytes and an 800 kbps peak, each eight-picture window
can hold 100,000 bytes. The 800 kbps candidate needs at least 202,667
bytes even with the 5% tolerance. Its rejection currently discards the
entire generated ladder, including 600 kbps, where 10,000 bytes per
picture would fit. The last whole rate whose lower bound fits is 789
kbps. This is packet arithmetic, not a prediction of encoder output.

For demo, title and cards, inspect text edges and watch for static holds
underspending the software floor. For moving graphics, footage and heavy
composites, inspect cuts, grain and the delayed tail for peak violations
and worst-frame loss. Recalibrate 4K separately. Require exact HEVC
Main10 for 10-bit. Alpha and odd 4:2:0 dimensions stay ineligible.
