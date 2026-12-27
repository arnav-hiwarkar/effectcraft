# Lane 9 — operator-calibrated VideoToolbox rate control

**Unmeasured.** An operator-selected quality point or an exact average with a
measured sample-size guard may prevent unexpected underspending. No speed,
size or decoded-quality gain has been established.

The standalone VT helper probes one exact plan and reports prepared
properties and final totals. The host now consumes these receipts and supports
[Main10](full-vt10.md). See [session admission and the engine probe plan](vt-scheduling.md)
for concurrent exports. An HEVC quality table must bind the project quality,
peak and reference size. The separate [automatic trial](full-intent.md) uses
the project quality setting and does not infer a VT point from kbps.

A grey probe or the first GOP cannot predict a noisy tail or scrolling text.
Even matching byte counts can hide damaged detail. Bind the operator's
choice to the complete request, compare the prepared receipt and count
actual video samples, including delayed output. A refusal can use software
before submission. Later failure must abort staging without retry. A bad
calibration can still waste a whole export or degrade quality.

For later Mac trials, alternate five or more whole exports per codec at
1080p and 4K, including fractional fps, long holds, cuts, noise, small text
and a large delayed final sample. Use identical input planes. Compare video
payloads alone against measured software bytes. Reject guarded misses over
5%, mean PSNR loss over 0.5 dB on any matched scene, visible detail loss,
incorrect timestamps, seek or decode errors, or no median wall-time win.
Include startup, drain, publication and process-tree peak memory. Inject
wrong depth, ambiguous calibration, changed rate properties, missing final
totals, late byte drift and cancellation. Reject any fallback after input,
partial publication or damage to an existing destination.

## Operator selection

For a reusable trial set `EFFECTCRAFT_HW_PAIR_GENERATION` to a unique,
nonempty machine and driver generation. Change it when replacing the
machine or driver stack. With a verified live session the host reports
`calibration_device=vtcal1:hevc:main:8:<16 lowercase hex digits>` for
HEVC Main, with analogous tags for Main10 and AVC High. Keep the value
from a completed export. It binds the generation, macOS version, encoder,
GPU registry ID and output format. It intentionally excludes duration and
rate for [sample and full validation](../vt-rate.md#search-a-supplied-sample-ladder).
Treat it as a local cache tag. It can change across boots or builds.

To replay measured settings add the observed value as a JSON string in
`calibration_device` on every point, using each format's own tag. The
host compares it after hello before opening a live job. A missing or
changed identity or missing live readback declines the pinned trial.
Unpinned tables remain explicit experiments. Keep their provenance
separate from automatic selection, which requires its own exact pair key.

Use one inline table as a single argument to native CLI render. This
hypothetical example is **not a measured calibration**. Replace the path
and the numbers with the trusted helper and independently chosen points.

```text
--video-helper 'vt-rate-v1={"program":"/absolute/path/to/helper","points":[{"codec":"hevc","profile":"main","bit_depth":8,"width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"fallback_kbps":15000,"bitrate_kbps":0,"vt_quality_permille":825,"max_kbps":20000,"frames":120,"match_video_bytes":6000000},{"codec":"h264","profile":"high","bit_depth":8,"width":1920,"height":1080,"rate":[24,1],"keyint":48,"fallback_kbps":12000,"bitrate_kbps":12000,"frames":240,"match_video_bytes":15000000}]}'
```

Use the original export bitrate for `fallback_kbps`. Exactly one row must
match codec, dimensions, rational fps, effective key interval and fallback
bitrate. Profile and depth must agree with H.264 High or HEVC Main at 8 bits.
Use zero `bitrate_kbps` and an explicit `vt_quality_permille` from 1 to 1000
for quality, or the original positive bitrate without quality for average.
The helper receives the selected row without the fallback key. An omitted
`max_kbps` requests no helper-imposed burst limit. Supply `frames` and
`match_video_bytes` together for a ±5% size guard, or omit both for an
unguarded trial. Even unguarded trials must confirm the exact properties
and both final totals. The prepared receipt in the export description
records the requested guard. The client logs validated sample totals on
flush. Size matching does not establish visual parity.

The table is limited to 128 points and 64 KiB. A malformed table or a
mixed list of exact and legacy adapters is a configuration error. Missing,
ambiguous, unsupported or conflicting points decline hardware before input.
Legacy `vt=/path`, `--vt-quality-permille` and ordered provider lists keep
their existing behavior when used separately. No builds, checks, tests,
benchmarks or CI were run for this lane.

## Offline average with a frame QP ceiling

**Opt-in, unmeasured.** Test whether the earlier quality loss came from
underspending on complex frames. Keep the software export as the reference.
Use one table per source and device. The lookup key has no content hash or
device identity. Identical settings on two scenes do not establish that the
same calibration is appropriate.

For example, suppose that a Main10 software export produced 3,003,000
video sample bytes over 60 frames at 30000/1001 fps. This illustrative
trial requests 1.25 times those bytes and a maximum frame QP of 26.

```text
--video-helper 'vt-rate-v1={"program":"/absolute/path/to/helper","points":[{"codec":"hevc","profile":"main10","bit_depth":10,"width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"fallback_kbps":15000,"project_quality":70,"frames":60,"match_video_bytes":3003000,"bitrate_kbps":15000,"max_kbps":54000,"max_frame_qp":26}]}'
```

Every row in this mode includes `max_frame_qp` (0–51), positive average
and peak kbps, exact frame count and the **software** video sample sum.
Exclude headers outside the samples, container overhead and audio. Keep the
original fallback kbps. Include the exact project quality only for HEVC
quality requests. Omit it for bitrate requests. Omit `vt_quality_permille`
in both cases. The average and QP ceiling are an experimental translation
of intent. The operator must establish visual parity independently.

The `effectcraft-helper-host` example `vt_sweep` accepts the absolute path and
one reference row. It prints a separate value for `--video-helper` on each
line. Pass one line as one argument per run. It never launches the helper.

```text
vt_sweep /absolute/path/to/helper '{"codec":"hevc","profile":"main10","bit_depth":10,"width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"fallback_kbps":15000,"project_quality":70,"frames":60,"match_video_bytes":3003000,"max_kbps":54000}'
```

The example holds the peak fixed while crossing QP ceilings 30, 26, 22
and 18 with 100%, 110%, 120%, 125%, 135% and 150% of measured bytes.
It rounds to whole kbps inside the window and drops duplicate rates.
The upper endpoint respects the peak and the helper's representable
average. At fractional frame rates the pictures starting within one
second can have a combined duration above one second. The sweep lowers
the top rate until its 95% floor fits the rolling peak budget, preserving
lower rates at each QP ceiling. See the [7.5 fps example](astra20-vt-calibration-r2314.md).
The sweep refuses a window with no feasible whole kbps. Keep the original
bitrate and quality trials as separate controls.

Both sides require the nominal payload
`bitrate_kbps × 125 × frames × den / num` to lie within 1.0–1.5 times
the software payload. At drain the actual payload must be inside **both**
that hard window and ±5% of the nominal payload. This intentionally rejects
a static title that underspends and a noisy tail that exceeds the ceiling.
A fractional cadence is compared before rounding. Each side counts delivered
samples through the delayed tail. A helper total alone cannot pass.

Before launching a calibrated helper, the host intersects the software
byte range with the offline average tolerance, rounding inward to whole
bytes. It rejects an impossible payload under the one-second peak. For
example, 60 frames at 30000/1001 fps, a 3,003,000-byte software reference
and an offline average of 12,000 kbps require at least 3,003,000 bytes.
A 12,000 kbps peak allows only 3,000,000 bytes in two windows of 30
picture starts. A 12,012 kbps peak permits that minimum exactly. Passing
preflight says nothing about how a real encoder will distribute those bytes.

For guarded averages and scalar trials, the host checks every delivered
sample on the decode timeline, including packets delayed until flush.
It enforces the requested [hard peak](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_dataratelimits)
over sliding one-second windows and stops if even the most favorable
remaining payload could no longer pass. A size miss is a calibration
failure. After dispatch it ends the export. The diagnostic includes
observed sample count and bytes, the reference and applicable rate controls.
Average-mode trials retain ordinary exchange sizing.

The helper checks hardware, profile, closed GOP, zero reorder, key interval,
cadence, Rec. 709 properties, average, one-second limit, `RealTime=false`,
[`PrioritizeEncodingSpeedOverQuality=false`](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_prioritizeencodingspeedoverquality)
and [`MaxAllowedFrameQP`](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_maxallowedframeqp).
It checks after preparation, first submission and trial output, then again
after live drain. The host requires matching `vt_rate_v1` objects at open
and flush, including `real_time=false`, `prioritize_speed=false` and the
exact `max_frame_qp`. Missing keys or changed values fail the trial. A
setter or readback refusal before input permits logged software fallback.
After input the export must abort staging. Never count fallback as a VT win.
Property readback cannot prove the QP of every encoded block.

### How to disprove the hypothesis on a Mac

Compare the same pre-encode planes and effective GOP. Before grading,
check range, frame count, depth, colour, seeking, IDRs, PTS and DTS on an
independent decode. Inspect actual QP distributions, luma and chroma edges,
gradients and the worst frames. Reject visible damage or timing errors.
As proposed parity gates, require mean PSNR loss ≤0.1 dB and worst 1% mean
loss ≤0.5 dB per scene against software, using the same source planes.
Reject the regime if no point has readback or parity needs over 1.5 times
software bytes. A passing budget by itself proves neither parity nor speed.

| Regime | Specific way to lose |
| --- | --- |
| Demo and heavy composites | Rendering dominates wall time even if the media engine wins. |
| Title and cards, including holds | Sharp strokes ring or the lower byte bound fails. |
| Moving graphics and footage | Cuts, texture and grain consume the peak or damage the tail. |
| 4K and fractional cadence | Transfer, drain or rounding dominates short exports. |
| HEVC Main10 | An 8-bit substitution, banding or different source planes invalidates the comparison. |
| Alpha, odd size, other colour or unsupported profile | Ineligible. Preserve the existing refusal or compatible software path. Never drop alpha, crop or reduce depth. |

Record per scene, codec, depth, size and device the input identity, requested
and confirmed controls, refusal stage, delivered video bytes, ratio, mean and
worst 1% PSNR and SSIM, time and peak process-tree memory. Alternate at least
five whole exports per pair, with startup, probe, drain and publication.
Report calibration cost separately, cold and warm medians, geometric mean,
worst regression and refusals. Retain software if the whole export loses.
No device result or speedup is claimed here.

## Testing asynchronous input depth

The standalone Mac helper reads `EFFECTCRAFT_VT_ASYNC_DEPTH` at startup.
Leave it unset for the existing four-picture control. Set an integer from
1 through 8 for a fixed queue or use `auto` for live sizing. To isolate
the effect of the pool and callback policy, compare 4 against the unset
control before testing other depths on the same calibrated job.
The depth limits the pictures still owed after a frame reply.
The helper reports it in `encode.opened.delay`. Reordering remains zero.

The experiment requires a session pool with IOSurface backing. CoreVideo
can recycle a buffer once its owners release it. The helper requests a
fresh allocation only below a threshold of depth plus one. If the pool
refuses because it reached the threshold and pictures are outstanding,
the helper first checks for callbacks already queued. If at least two
callbacks are missing, it requests completion through the oldest missing
picture and retries. If that is insufficient, or there is no younger
picture to keep in flight, it completes all outstanding work and retries
once. Persistent exhaustion fails the job. A driver that holds every
surface until full completion can make this extra call a net loss.

For an exact match on the first validated open in this mode, the verified
hello trial also supplies the configuration record. Other opens still run
a disposable trial. The helper retains only the record bytes. Every live
stream gets a new compression session and independent property readback.
The first live picture must be an IDR matching the announced configuration.
Each batch, including the final drain, must cover consecutive input times
with equal presentation and decode timestamps. A synchronous drop, missing
tail, duplicate packet or second flush fails the job.

A depth of 8 allows nine sources during submission. At 3840×2160 their
active planes alone occupy about 112 MB for NV12 or 224 MB for P010.
Driver storage, pitch, packets and the host exchange file are additional.
This path still transfers the input through the exchange file. Scheduling
can change compressed bytes. Repeat the matched-size and decoded-quality
checks above for every depth. Reject a depth for pool starvation, timeout,
order or quality failure, or no whole-export gain. A producer already
slower than the encoder may see no gain. The queue test uses simulated
ticks and cannot establish a hardware speedup.

### Sizing the queue from live output

Set `EFFECTCRAFT_VT_ASYNC_DEPTH=auto` in the helper's environment.
The helper retains one continuous live stream. It advertises a fixed
ceiling at open so the host can reserve the flush region once. The ceiling
is the smaller of eight and the number of full active pictures in 128 MiB
minus one for submission. At 3840×2160 this allows eight delayed NV12 or
four delayed P010 pictures. If two sources cannot fit, the helper declines
before live submission. The allowance excludes row padding, driver storage,
packets and the host exchange file.

Start with a target of one delayed picture. Exclude the first IDR and
allow a ceiling's worth of warmup submissions after startup and each
increase. For every 32 subsequent submissions, divide validated callback
count, capped at 32, by elapsed wall time including producer gaps. This
estimates sustainable delivery under the current load. It cannot measure
hardware utilization. A trial doubles the target up to the ceiling when
at least a quarter of submissions force earlier frames to complete and
those calls occupy at least an eighth of elapsed time. Keep the increase
only if the next window improves throughput by at least 5%. A plateau
restores the prior target. Pool pressure stops exploration and rolls back
any unfinished increase. The target affects the next submission. Existing
debt and the final drain remain covered by the advertised ceiling.

The render log reports the final target and ceiling, observed peak pending
pictures, submission and completion times, pool recovery calls and drain
tail. A target marked “trial” did not finish its comparison. The latest
sampled rate and reference rate describe the last complete comparison when
one exists. A host slot wait can overlap work in the helper, so adding
the times would double-count work. See the
[flush receipt](../video-helper-protocol.md#videotoolbox-queue-receipt).

Compare against fixed depths 1, 2, 4 and 8, with equal rate and quality
controls and at least five alternating whole exports per eligible scene.
Include short titles and cards, slow demo and heavy renders, moving layers,
decoded footage, UHD and Main10. A scene change can bias sequential windows.
Verify first-frame and drain latency separately. Reject a gain that requires
fallback, loses decoded quality, violates the output budget or disappears
once startup and drain are included. Keep alpha and odd geometry on their
existing paths. These thresholds are experimental and unmeasured.

## Calibrate a scalar quality point

Use one measured software video payload per source, device, queue depth
and export setting. The following numbers are illustrative. The optional
list selects independent quality trials. Omitting the list keeps the
offline average and maximum QP sweep.

```sh
cargo run -p effectcraft-helper-host --example vt_sweep -- /absolute/path/to/helper \
  '{"codec":"hevc","profile":"main10","bit_depth":10,"width":3840,"height":2160,"rate":[30000,1001],"frames":60,"keyint":60,"fallback_kbps":15000,"project_quality":70,"match_video_bytes":3003001,"max_kbps":54000}' \
  --quality-permille=750,800,825,850,900
```

Each output line is one complete argument to pass after `--video-helper`.
Use one line per run. A row with no frame count cannot substitute for a
guarded row with the same lookup key after a trim. Recalibrate edits even
if their duration is unchanged. The key cannot identify the source pixels
or device. The sweep checks inputs and generates trials only. It cannot
measure or select a winner. Reject software fallback, compare successful
points against the original planes, and refine around the best measured
match. A nonmonotonic response can defeat a binary search.

Scalar sweeps and quality-mode `vt-intent` set `quality_first: true`.
This launch-only option requires a peak, a matched payload and scalar
quality with zero bitrate. It requests and verifies both `RealTime=false`
and `PrioritizeEncodingSpeedOverQuality=false` at preparation, after the
first submission and at drain. The host checks both flags in the open and
flush receipts. Omit the option on a manual row for the original scalar
control. Neither trial enables reordering.

For a separate native Mac experiment, add `"lookahead_frames":4` or
`"spatial_qp":true` to the scalar sweep reference above. Use one change
at a time, then the combination. Keep `EFFECTCRAFT_VT_ASYNC_DEPTH=4`
for the controls and trials. Lookahead requires a fixed queue depth at
least as large as the window (1–8), quality below 1000, and at least two
more pictures than the window because the first IDR is forced out. The
helper sets the frame delay cap to the same window before requesting
[lookahead](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_suggestedlookaheadframecount).
Use `"spatial_qp":false` to disable adaptation for a paired control and
`true` to allow the encoder's [default spatial QP adaptation](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_spatialadaptiveqplevel).
Omit either key to leave that setting untouched. A rejected property or
different readback disqualifies the trial. Matching readback proves only
the settings. The encoder still chooses how much analysis to use.

Compare against the scalar control on identical planes at equal video
bytes and against the patched software ladder. Keep hardware experimental
if it recovers less than 0.3 dB, slows by over 15%, or loses over 15%
BD-rate to software. Record failed and fallback trials separately.

Rebuild the standalone helper for exact quality rows and quality-mode
`vt-intent`. Before advertising or reusing a disposable probe, the helper
reads quality and the inactive average after that probe drains. It checks
both again after the first live IDR, before returning the packet.
At open and flush it must return `hardware: true`, the matching
`vt_rate_v1` object and `vt_quality_permille`, and two additional fields.
`vt_quality_f64_bits` is the unsigned integer bit pattern of the numeric
[Quality](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_quality)
readback converted to binary64. The host permits the requested double and
its exact binary32 round trip. `vt_average_bps` must confirm the inactive
[average bitrate](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_averagebitrate)
of zero. A missing property, a competing average, a changed cap or nonzero
reordering disqualifies the trial. An older helper missing the evidence at
open declines before submission. Failure at drain aborts publication even
with matching sample totals. The diagnostic legacy point stays separate.

These are point-in-time checks. They cannot prove the quality of individual
frames, rule out temporary drift or establish equivalence to another
encoder's quality scale. The automatic intent estimate is still unmeasured.

### Stop an impossible scalar trial early

The host checks the copied packet lengths independently of the helper.
For a capped scalar point it verifies the one-second
[DataRateLimits](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_dataratelimits)
budget against every rolling second, including bursts split across replies
and the delayed tail. Each packet counts at its decode timestamp. With
zero reorder and uniform spacing, a half-open second contains at most
`ceil(rate[0] / rate[1])` packet starts. A packet exactly one second old
expires before the next enters the sum. Capped scalar points requiring
more than 65,536 retained sample lengths are unsupported.

For a guarded scalar point, each remaining picture needs at least one byte
because the protocol rejects empty samples. Reject when this minimum total
exceeds 105% of the reference or the first burst leaves too little space
for the rest of its window. Take the shorter of the clip and one second
as the window length in pictures. After reserving one byte per picture,
each remaining group can add at most the peak minus that window length.
Even a partial tail fits inside a window ending at the last sample.
If the optimistic total falls below 95%, no suffix can recover. This
also catches impossible tables before launch. At 30000/1001 fps, 31
pictures with a 1000-byte peak and a 2000-byte reference can still fit
after a 900-byte opening picture. An 899-byte opener leaves at most
1899 bytes, so the rest of this trial can be discarded. This arithmetic
example omits real codec overhead.

An early host refusal reports the observed prefix in samples and bytes,
the quality point, and any requested reference and peak. Do not treat
this prefix as a completed file. Budget misses end the trial without
counting a helper crash. After input,
the export fails and the staged movie is discarded. On success, all the
usual drain, byte, timestamp and readback checks still apply. Early exit
can save work on rejected candidates only. Measure the full sweep and
report any in-flight rendering or encoding separately.
