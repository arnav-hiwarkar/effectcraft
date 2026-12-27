# Closed B pictures in MP4 exports

Source only, uncompiled and unmeasured. Both experiments are off by default.
The existing built-in H.264 Balanced and Quality paths already reorder pictures.
Use the same installed encoder on both sides of each comparison.

## What could win

On sustained, correlated motion, prediction from a future anchor may save at
least 5% of video sample bytes at equal decoded quality. This is a compression
hypothesis. Fixed target rates can spend the savings on quality. At an identical
target, smaller files alone can also mean lost detail. Sweep rates and compare
over common decoded quality. With a single B between anchors, if half of the
control bytes belong to pictures replaced by B pictures, those pictures must
save at least 10% even with no change in anchor cost. More frequent IDRs raise
that hurdle. A 5% payload reduction alone cannot explain a 10× cold export.

## Forced cuts in the one-B hardware trial

The hypothesis for moving graphics and panning footage is at least 5% fewer
video bytes at matched decoded quality against the same encoder with B
pictures disabled. Reject a smaller saving or any sync or seek regression.
Checking the cut schedule cannot itself save bytes. The comparison remains
unmeasured across the regimes below.

To disprove the host's timing guarantee, use a four-picture interval and
insert an extra IDR at picture 2. Return pictures 0, 1, 2, 3, 4 in order
with DTS starting at −1 and omit the IDR at 4. Every timestamp is present
and the maximum gap still passes. The host must refuse this drain. Also
try returning anchor 4 before picture 3 in a separate batch. Reject the
anchor before it reaches the muxer. As a control, end on the scheduled
IDR at 4 with a reordered pair wholly inside the previous group.

## Selection and timing

* For the [process hardware helper](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md),
  set `EFFECTCRAFT_HW_BFRAMES=1` with VBR and a key interval of at least three.
  Use `0` or unset for the control. The Linux and Windows helper requests
  one B on its selected provider. H.264 High, HEVC Main and Main10 remain
  subject to their usual profile, layout and driver restrictions. The live
  process receives twelve disposable moving-bar pictures. The first four must
  return in display-index order 0, 2, 1, 3 with IDRs at 0 and 3, a real B at 1,
  and DTS −1, 0, 1, 2. Probe and movie share a process. Subtract the same
  twelve-picture origin from both timestamps. Force another IDR at movie zero
  and each requested interval. Reject unpaired anchors, reordered sync samples,
  missing times, shifted timestamps, changed sets or unfinished drain. The
  eight-picture output delay is distinct from the one-picture decode lead.
* On Linux, use `--video-helper kvazaar-b8=/absolute/path/to/kvazaar`
  or the existing `@sha256:HEX` pin syntax. Use `kvazaar` as the control.
  Only 8-bit opaque limited Rec. 709 HEVC is eligible. The maximum key interval
  K must be at least nine. Request closed prediction groups of eight with
  period `8 × floor((K − 1) / 8)`. An eleven-picture trial requires a reordered
  B and a second IDR at eight or nine. Apply the observed counting convention
  at the real period and reject a changed cadence. Match the control to this
  **actual** interval. The trial parameter sets must survive the real run.
  Raw Annex B has no packet clock. Recover POC with the decoder's wrap and
  reference rules. Start each closed group at its IDR ordinal, map POC to
  presentation index, and use the SPS reorder bound for the fixed decode lead.
  Refuse multiple temporal layers, hidden pictures and unsupported bounds.
* Calibrated VideoToolbox, fixed QP and AV1 recipes retain their own contracts.
  A rejected open may fall back before submission. Report that as a refusal.
  After submission, any timing or syntax failure ends the export.

For rate N/D and decode lead L, packet n has DTS `(n − L) × D` and the
display frame f has PTS `f × D`, in units of 1/N. The MP4 sample offset is
PTS minus DTS. The video edit skips `L × D` and retains the full frame span.
Audio has its own priming edit. At each IDR all earlier display indices must
already be present and the IDR must display at n. Even a complete permutation
can violate this condition. Reject an IDR that discards prior pictures after
reordering has begun.

## How to disprove it

For every provider, profile and scene, keep input planes, build, device,
colour, cadence, resolution, frame count, audio and quality target fixed.
Record the actual encoder receipt, signed clock, IDRs, bytes, peak memory,
startup, drain and total export time. Require separate evidence of equal
quality, including per-plane comparisons and inspection of text and gradients.

The `effectcraft-export` example `bframe_pair NO_B.mp4 B.mp4` compares two
already exported movies. It rejects different sync schedules, incompatible
formats, dropped or repeated timestamps, edits that shorten the tail, changed
audio payload or timing, and missing real reordering. It compares fresh native
seeks around each sync point and at the last picture with sequential reads.
It rejects `100 × candidate_video_bytes > 95 × control_video_bytes`. Exact
5% qualifies for the byte threshold. Use clips that span several IDRs. A
one-picture tail is a correctness control even when the entire short clip
cannot reorder. The tool cannot establish source identity, equal quality or
independent decoder behavior.

Independently decode every frame and seek from every IDR, including one
picture before and after, against the same movie decoded continuously.
Use a moving frame counter and sample-aligned audio clicks at 24000/1001,
30000/1001 and 60000/1001 with 44.1 and 48 kHz audio. Include 1, 2, 3,
K−1, K, K+1 and 2K+1 pictures. Inject a duplicate PTS, shifted DTS, missing
anchor, stale probe picture, IDR with a presentation hole, CRA, cancelled
drain and truncated final packet. Require failure without publication.

| Regime | Prediction and strongest counterexample |
| --- | --- |
| Demo / mixed motion | Correlated runs may benefit. Cuts can erase the saving. |
| Title and cards / held | Existing skips are cheap. Look for added syntax and IDR cost. |
| Moving graphics / correlated | Track subpixel edges and occlusions through reordered pairs. |
| Footage / correlated or noisy | Test pans and grain separately. Noise can defeat both predictors. |
| Heavy effects / render bound | Charge render time and extra delay. No wall-time gain assumed. |
| 4K / throughput and memory | Charge queue and drain peaks. Oversized samples must fail safely. |
| Alpha / refusal | Require preserved alpha through the appropriate path. Exclude fallback from wins. |
| 10-bit / hardware Main10 | Check low-bit ramps, depth, range and chroma. Software B8 must refuse. |
| Odd dimensions / refusal | No silent padding, crop or downshift. Count rejection separately. |

Kill on any sync, seek, decode, depth or publication failure, or less than
5% matched-quality video savings in the claimed regime. Report each result,
geometric mean of byte ratios and worst regression. Keep refusals visible.
Until these measurements exist, hold promotion.
