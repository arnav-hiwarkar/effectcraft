# HEVC loops longer than the comparison window

**Unmeasured.** This extends the existing opt-in `EFFECTCRAFT_SPLICE_REPLAY=1` path. It keeps the existing constant-QP, closed-group and settled CPU requirements. It targets repeated motion on generated solids with exact position keys, including a moving card whose position cycles at a different cadence from the keyframes.

## Why a short loop misses

A loop of 11 poses with a 30-picture key interval returns to the same group phase every 330 pictures. The rolling window keeps only eight complete groups. Every visit to one of the eleven phases can therefore evict another phase before its next use.

When two rotations outside that window can fit, the planner tries to reserve space for the evaluated inputs of all complete groups and one index per group. It uses the existing job reservation after the ordinary dictionary has been funded. Refusal leaves the original plan intact. Only fresh groups contribute samples. Neither pixels nor extra renderer evaluations are needed. Scratch is released before packet storage begins.

The planner considers only the uninterrupted fresh suffix after the last ordinary hit. It reads the groups backwards, comparing full activation and position sequences across all layers in forward order within each group. A prefix of length B matching the end of a sequence of N groups proves a period of N minus B groups. The proof requires at least two full rotations. Another partial rotation of whole groups can also match. The last incomplete group always stays fresh.

An intro may contain earlier hits. For example, with two identical intro groups followed by two eleven-group rotations, the second intro group reuses the first. The second rotation starts at timeline group 13 but only twelve fresh groups have been encoded. Its eleven sources start at fresh index one. All later hits name the first encoded rotation directly. The existing packet dictionary still checks IDR syntax, timing, packet counts and capacity before reuse. See [splice seams](splice-seam.md).

## Falsification

Compare on and off with identical renderer choice, key interval and encoder options. Inspect the planned and muxed counts separately. Require identical packet data, sample durations, sync positions, PTS and DTS, plus cold seeks across the last intro frame, repeated motion and the final partial group. Change one interior pose or activation flag. Lower the budget until only the ordinary dictionary fits. Include long unique motion to measure the cost of retaining proof data with no hits.

Without an intro, twelve 330-picture rotations need 132 groups. Eleven fresh groups would leave 121 eligible for replay. At equal group cost, all extra work and unaffected baseline time combined must fit within about 1.67% of the original time in addition to that fresh work to reach 10×. Earlier shortcuts, unequal group cost, packet overflow, rendering, audio and mux cost all affect the actual ratio.

Screen demo, title, cards, moving solids and UHD loops separately. Real footage, expressions, effects, adjustment layers, mattes, moving shutters, Preserve Transparency and alpha are outside this suffix proof. Main10 is eligible only through the existing byte-render proof. No relaxation applies to odd geometry, padding, native VFR holds, hardware or deep rendering.
