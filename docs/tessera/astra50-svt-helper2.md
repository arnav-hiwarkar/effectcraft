# Shared AV1 input and rate evidence, second pass

## Before implementation

Base aba7cc41c on the fork. The integration log through 01:40 IST and
[the earlier design](astra20-svt.md) already cover SVT1, P4/6/8/10 and
a single-preset log-linear gate. Keep the installed CLI, explicit pin,
grain policy and fallback paths. No new encoder dependency in the app.

* The [SVT 4.0.0 public API](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.0.0/Source/API/EbSvtAv1Enc.h)
  specifies blocking low-delay packet retrieval. The
  [encoder guide](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.0.0/Docs/svt-av1_encoder_user_guide.md)
  describes preset and rate control requests. Exercise the actual ABI
  and inspect its output before trusting successful parameter submission.
* [Linux tmpfs](https://www.kernel.org/doc/html/latest/filesystems/tmpfs.html)
  can swap. Budget the shared pages and test release before reuse.
  Neither a small socket payload nor a successful mmap proves a speedup.
* The [BD metric study and references](https://github.com/FAU-LMS/bjontegaard/blob/main/README.md)
  motivate checking interpolation sensitivity on sparse curves. Compare
  shape-preserving cubic integration against the existing linear gate.
  A favourable interpolation alone must never qualify a preset.

**Hypothesis.** On cheap graphics with a costly native encoder, a single
pinned SVT start and import through two slots might save enough time for
10×. First kill that claim wherever non-encoder work alone exceeds 10%
of baseline wall. Challenge soundness by wrapping the slots immediately
after import, including at a key boundary, versus identical pictures
retained intact through drain. Fail on any decode divergence, silent
preset substitution, header change, missing release or excessive delay.
Reject a quality win that disappears under the second interpolant.

**Design.** Drive the real SDK through the wire with high-contrast Y/U/V,
verify independent decode and include a no-reuse control. Keep evidence
scoped to each pinned rung. Retain all earlier budgets and the 12-scene
census, including short titles and cards, fractional demo, moving
graphics, footage, heavy renders and UHD. Alpha, 10-bit and odd inputs
are refusal controls. Report lab checks separately from cold whole jobs.
