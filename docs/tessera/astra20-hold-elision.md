# Held pictures across CPU export passes

**Code and source analysis only. Uncompiled, unmeasured, no parity verdict.**
The whole-frame hypothesis fails on the moving cards benchmark. Keep these
experiments opt-in. The numbers below count potential work, never wall time.

## What can be skipped

* `EFFECTCRAFT_TESSERA_HOLDS=1` extends [M5](m5-holds.md). Sparse GOP passes
  can carry one finished 8-bit 4:2:0 picture across calls, including a call
  that requests a single picture. Compare every requested index with the
  retained index in one exact proof. A hit needs no draw or conversion.
  A duplicate or equality with the next sample only selects a candidate to
  retain. Slot numbers are local to one proof. An all-hit pass returns the
  original planes without calling the frame scheduler.
* Also set `EFFECTCRAFT_SPLICE_REPLAY=1` for [closed-group replay](m5-loop.md).
  The integrated exact-pose path compares up to eight **fresh** groups.
  A mismatch becomes a new candidate. Compare corresponding positions jointly
  in batches of up to 64 samples, including the last partial chunk. A timeout or an
  unknown leaves the remainder fresh. In Intro, A, A, Pulse, A, Pulse
  the last Pulse starts at output group 5 and reads fresh group 2.
  Only immediate constant-QP HEVC Main or Main 10 from a certified
  8-bpc render with verified packets can skip the encoder. No cadence change or dependent-sample
  copying. A short final group stays fresh. Audio advances on output time.
  The existing solid dictionary remains the first choice when eligible.
* Alternatively add `EFFECTCRAFT_TESSERA_CARD_HOLDS=1` to the holds switch
  to try **spatial** reuse on parallel CPU passes. Up to four moving
  shapes, including at least one animated rotation, may sit in a stack
  of up to 48 full-duration generated layers. Recompute all movers'
  bounds at both times, round outward to whole chroma cells and redraw
  the complete stack inside the union. Copy the previous planes and
  convert just the patch. Empty, unknown or large bounds take a full
  draw. Only undithered Eight with the CPU sink experiment off.
  This saves no encoder submissions and incurs a full plane copy per patch.

The exact path accepts up to 16 independent solids, fixed shape trees or
plain printable ASCII titles in the bundled regular face. No text runs,
animators or animated filter controls on titles. Static built-in drop
shadow and glow may process layer content locally. The queue may attach
an expression host and shared layer caches. Proofs examine the immutable
job and refuse expressions, file inputs and proxies. No retained picture
or packet crosses jobs. Unsettled or partial rendering, per-frame logs,
persistent reuse, shutter reads and fields bypass the new paths.
Plane capacity is charged to the memory accountant, capped at 16 MiB and
the job cache limit. Existing HEVC storage limits and fallback apply.

## Attempt to disprove it

The fork benchmark generator at 6bb760b9c is the basis of these predictions.

| Regime | Prediction and counterexample |
| --- | --- |
| Title, 1080p | At 30 fps the three lines nominally rest from 0.9 through 5.1 seconds. At most 126 repeated samples out of 180 on that plateau. Exact evaluated values, admission and scheduling decide actual sharing. Serial batches already share consecutive holds. Only one entire default 60-frame GOP fits inside the pause, so expect zero segment hits there. At a requested interval of 30, four aligned groups fit and three could replay. |
| Cards, 1080p | Both stars translate and rotate throughout. Zero whole-picture holds, below the 20% threshold. The spatial experiment can avoid drawing and converting unchanged surroundings between passes. A distant request can enlarge the union enough to lose the benefit. |
| Demo, moving, footage, heavy effects | Nested or 3D scenes, untracked sources, adjustments, temporal effects and unsupported stacks decline. Dense admitted motion can lose to evaluation, planning or memory traffic. |
| 4K | A tight UHD picture occupies about 11.9 MiB and can fit the slot. The existing lane memory cap usually selects serial rendering here. A 30-frame cards clip has no second automatic GOP. |
| Alpha, 10-bit, odd sizes | No new alpha or deep-plane reuse. Decline padded coded sizes and odd spatial patches. No conversion downgrade. |

Reject on a single stale picture, missed read, wrong chroma cell, lost pulse,
seek failure, audio gap, wrong count or continuation after cancellation.
Compare every plane with an uncached full render, then independently decode
and seek across seams with nonrepeating sound. Include reversed sparse
requests, packer changes, low memory, fallback fonts and trims.

For each scene count whole pictures saved over the original pass scheduler
divided by **all** output pictures. Report muxed replay separately and
never double count it. For spatial reuse divide the sum of untouched pixels
by all canvas pixels over the job, including cold draws and refusals.
Debug logs under `effectcraft_export` give carry counts and redraw areas.
Run matched cold pairs through publication and report per-scene wall time,
peak memory, geometric mean and worst regression. No 20% coverage pass
or end-to-end speedup has been established.
