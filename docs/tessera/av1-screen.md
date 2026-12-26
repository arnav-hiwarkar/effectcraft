# AV1 screen search for graphics exports

This Linux experiment is opt-in and unmeasured. It changes the mode search
requested from an installed encoder. Encoded bytes and decoded pixels can change.

Use one of these arguments per run of the same AV1 MP4 render. Replace HEX
with the trusted executable's 64-digit SHA-256 and supply its absolute path.

    --video-helper svt-av1@sha256:HEX=/opt/svt/bin/SvtAv1EncApp
    --video-helper svt-av1-scene@sha256:HEX=/opt/svt/bin/SvtAv1EncApp

The first is the control. The second adds a scene decision before the
[installed software trial](opus-software.md). Both use P10, 8-bit progressive
opaque Rec. 709 I420 and the requested bitrate. The trial and movie use
the same selected search setting. Standard open refusal, packet validation,
cancellation and publication rules still apply.

## What the hint means

Antialiasing can defeat a colour-count detector even on a simple title.
The project already knows whether those edges came from text or shapes.
For a graphics span the adapter requests `--scm 1`. This asks SVT for
palette and intra block copy search. The installed preset decides which
partitions and modes to evaluate. For example, a palette can describe a
small set of local colours even if a whole frame contains many more.
See the [parameter table](https://github.com/AOMediaCodec/SVT-AV1/blob/main/Docs/Parameters.md),
[palette description](https://github.com/AOMediaCodec/SVT-AV1/blob/main/Docs/Appendix-Palette-Prediction.md)
and [antialiasing discussion](https://github.com/AOMediaCodec/SVT-AV1/blob/main/Docs/Appendix-Antialiasing-Aware-Screen-Content-Detection-Mode.md).

The classifier runs at most once per opening, only when an eligible recipe
asks. It examines video layers intersecting the interval from the first to
the last sampled composition time. It accepts text, solids and simple
flat-painted shapes. Footage anywhere in the interval, nested compositions,
gradients, masks, effects, styles, motion blur and 3D disqualify the hint.
Large graphs and deeply nested shapes also keep the standard settings.
The scan can include occluded layers. It does not evaluate expressions,
count rendered colours, compare frames or skip rendering.

Check `timing.encoder` for the selected executable and the search request.
A successful trial verifies stream compatibility. It cannot show whether
this build used either tool. Count fallback separately. If the preset
ignores the setting, retire this recipe for that build.

## Decision experiment

All rows below are planned, with no measurements yet.

| Regime | Expected treatment | What could disprove the idea |
| --- | --- | --- |
| Demo | Classify each exported span independently | A mixed span receives the screen request |
| Title and repeated glyphs | Graphics | Ringing, colour bleed or poor edge quality at matched VMAF |
| Flat cards and icons | Graphics | Baseline adaptive search already chooses the same modes |
| Moving text and shapes | Graphics without blur | Extra search outweighs any coding gain |
| Footage, including a late cut | Standard P10 | A title at the start biases the whole decision |
| Heavy effects, gradients, precomps | Standard P10 | A nested gradient escapes detection |
| 3840×2160 | Same rules, measure sustained runs | Rendering or transfer dominates |
| Alpha output, 10-bit or odd dimensions | Existing helper refusal | Any silent flattening, truncation or padding by this recipe |

Compare four or more overlapping bitrate points with the same executable,
project, frames, worker budget and colour pipeline. Independently decode
and verify frame count, ordering, seek points, colour and audio sync.
Measure actual video bytes, decoded quality including chroma, encoder time
including trial, and end-to-end time including publication. Compare at
matched quality and inspect text edges. Reject any correctness regression.
Drop the performance hypothesis if titles and cards gain less than 1.3×
in speed and save less than 10% in bytes. Report the worst scene separately.
If the unaffected critical path alone takes more than 10% of baseline export
time, search changes alone cannot yield a 10× export in that regime.
