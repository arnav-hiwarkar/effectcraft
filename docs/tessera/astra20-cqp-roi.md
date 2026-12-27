# Fixed HEVC luma QP and packet readback

**Source experiment, unbuilt and unmeasured.** On long, encode-bound HEVC
exports a fixed QP might reduce rate-control work. A driver can accept a
setting and silently ignore it. Keep only guarantees visible in the output.
No speedup or quality parity has been demonstrated.

## Live session matching experiment

**Hypothesis.** The plain `-cqp` selectors can accept a matching QP echo
and three valid samples from a probe with a different cadence or key
interval. Those settings need not change the slice QP. Binding the packet
count, delay and forced-IDR receipt to the named adapter's open should
reduce false matches before movie input. A matching receipt still cannot
prove where the samples came from or that a driver honored an ROI map.

**Disproof.** Hold the QP, configuration and sample bytes constant.
Remove the live receipt, change only the cadence, report fewer checked
packets or make the preroll inconsistent with the delay. If any variant
reaches sample verification, or the matching control fails to reach it,
reject the change. A conflicting bitrate override or an unrequested
preset must also fail. Keep the separate slice checks through drain.

## Opt-in scope

Use the existing [process provider setup](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md)
and leave `EFFECTCRAFT_HW_RATE` unset. A render can use these options with the
operator's chosen helper path and matching `EFFECTCRAFT_HW_PROVIDER=nvenc`.

```text
--video-helper nvenc-cqp=/absolute/path/to/hwencode-provider
--format hevc --profile main10 --rate-control quality --video-quality 70
```

The other selectors are `amf-cqp`, `qsv-cqp` and `vaapi-cqp`. Keep the
provider environment value unsuffixed. VAAPI is Linux-only. The trial
uses the project's HEVC quality-to-QP mapping at both depths. It requires
progressive limited Rec. 709 HEVC Main or Main10 and a key interval of
at least two. H.264 keeps its bitrate policy. The existing `-intent`
selectors retain their average/peak mapping. No new default selection.

| Candidate | Requested control with B pictures disabled |
| --- | --- |
| NVENC | constqp and one QP |
| AMF | cqp with equal I and P QPs |
| QSV | quantizer scale with unit I factor and zero offset |
| VAAPI | CQP mode and one QP |

All four request zero bitrate and omit VBV controls. Installed encoder
versions and drivers may reject these arguments or interpret the scale
differently. The probe checks the resulting syntax before movie submission.
An explicit VBR or CBR override suppresses this capability.

## What can be verified

The optional v1 control `hevc_cqp` must appear on the matching capability.
The host sends it in `encode.open` with zero bitrate and no VT point.
The bridge returns the requested QP, mode, zero rate fields and
`driver_readback: false`. Named adapters must report a live forced-IDR
probe matching the device, codec, dimensions, rational cadence and key
interval. Exactly three checked packets plus the declared delay must
account for the preroll. Plain selectors reject unsolicited presets and
reduced input counts. Tuned selectors retain their own input contracts.
The low-level unnamed helper API retains its legacy sample checks.

The same live encoder supplies the first three
black preroll samples, each at most 192 KiB before base64. The host parses
them as IDR, P, forced IDR using the session's hvcC. It checks the QP
from PPS initial QP plus the slice delta. The same check covers every
independent movie slice, including delayed packets. Reject reordering, B
pictures, dependent segments, non-IDR intra slices, coding-unit QP deltas,
PCM and transquant bypass. A driver that permits adaptive QP but happens
to leave it unused can therefore be refused.

The estimated video byte target from [rate intent](full-intent.md) remains
a separate publication guard. A miss over 5% aborts staging. Before movie
input the host can try another adapter or fall back. After submission an
error ends the job. Receipts separate requests from observed sample bytes,
average bits per second at the rational cadence and, for AVC and HEVC,
minimum and maximum slice luma QP. The counts exclude disposable pictures,
audio, configuration records and container overhead. Only completed drains
publish the measured summary.

**Kill verdict.** The bridge cannot distinguish a driver honoring its
native CQP control from a driver producing identical fixed-QP syntax by
another route. It cannot prove native CBR, peak enforcement or hardware
execution independently. Claim only emitted syntax and average output rate.
The pipe carries no per-picture regional map or independent block-level
feedback. Equal slice QPs can hide different regional deltas in adaptive
streams. ROI stays disabled. The host declines analytic regional hints
while submitting the original picture once. No vendor readback is inferred
from a command, capability string, frame size or helper echo.

## How to disprove it

- Echo the requested QP but change only the predicted probe picture, then
  only a movie slice on drain. Require pre-input refusal in the first case
  and no destination replacement in the second. Repeat with CU deltas
  enabled, a missing probe, a mixed bitrate request and a different depth.
- Compare two well-separated requested QPs on the same content. A driver
  returning the same slice QP for both must fail at least one trial. An ROI
  experiment would need independently observed regional QPs, including an
  unchanged control area and a moving target. Whole-picture size cannot
  pass that test.
- Compare the same device and build against plain bitrate, translated
  bitrate and built-in HEVC. Include process start, preroll, input,
  encoding, drain and publication. Report refusals and failed exports
  alongside per-class time, geomean and worst regression. Decode and
  compare timing, seeks, depth, colour and worst-frame luma/chroma at
  comparable bytes. Reject promotion on correctness loss, unacceptable
  quality, frequent budget failures or no repeatable whole-job gain.

| Regime | Expected failure or opportunity, unmeasured |
| --- | --- |
| Demo and short clips | Startup and preroll can exceed saved work. |
| Titles | Sharp glyph edges can lose detail even at a matching luma QP. |
| Cards | Cheap static predictions may fall below the size guard. A repeated image cannot establish cadence. |
| Moving graphics | Hard edges stress quality. No local QP benefit is assumed. |
| Footage and grain | Variable complexity can overshoot the size guard. |
| Heavy effects | Rendering limits the possible gain. |
| Sustained 4K | Best encode-bound candidate. Upload, copies and IDR limits can dominate. |
| Alpha | Preserve the existing alpha error. The probe cannot establish transparency. |
| Odd dimensions | Preserve the 4:2:0 size refusal before encoding. |
| Main10 | Require matching P010 or planar depth, inspect low-bit ramps and reject driver QP offsets. |

Even eliminating all rate-control time would require it to consume at least
90% of the original wall time for a tenfold gain. The alternative regime
worth measuring is a quality job moving from CPU fallback to a media
engine. Separate that routing gain from any effect of fixed QP itself.
