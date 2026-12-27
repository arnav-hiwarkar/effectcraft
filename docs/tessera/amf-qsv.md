# Explicit AMF and QSV rate trials

These are opt-in requests for the Linux and Windows process provider.
Hardware acceptance, speed, quality and energy use remain unmeasured.
Use a trusted installation as described in the
[provider setup](../../helpers/craft-hwencode/src/bin/hwencode-provider/proc-providers.md).
The host pins the API separately for each child. On Linux, QSV still
requires an Intel render node. No binary or driver is bundled.

| Selector before the equals sign | Requested control | Eligible output |
| --- | --- | --- |
| `amf-speed-vbr`, `amf-balanced-vbr`, `amf-quality-vbr` | AMF quality preset with peak VBR | H.264 High or HEVC Main/Main10 at explicit bitrate |
| Same AMF prefixes ending in `-cqp` | Equal I and P QP, zero bitrate | HEVC Main/Main10 at project quality, key interval ≥ 2 |
| `qsv-lp7-vbr`, `qsv-std7-vbr` | Low power on/off, target usage 7, async depth 4, peak above target | Same as AMF VBR |
| `qsv-lp7-cqp`, `qsv-std7-cqp` | Same power, usage and queue controls, quantizer scale with zero bitrate | Same as AMF CQP |

Replace 7 with any integer from 1 through 7. The original unsuffixed
QSV power trials keep depth one and their bitrate policy. AMF uses
low latency in the table above and transcoding in the B1 trial below. Neither its usage nor its speed preset
certifies reduced power. See the [AMD option tables](https://github.com/GPUOpen-LibrariesAndSDKs/AMF/wiki/AMF-Encoder-Settings-and-Tuning-in-FFmpeg)
and [FFmpeg QSV controls](https://ffmpeg.org/ffmpeg-codecs.html#QSV-Encoders).

Example render arguments, one trial per comparison run

```text
--format hevc --profile main10 --rate-control quality --video-quality 70 --video-helper qsv-lp7-cqp=/absolute/path/to/hwencode-provider
--format hevc --profile main --rate-control bitrate --bitrate 12000 --video-helper amf-balanced-vbr=/absolute/path/to/hwencode-provider
```

Leave `EFFECTCRAFT_HW_RATE` and `EFFECTCRAFT_HW_BFRAMES` unset.
Explicit VBR is compatible only with the VBR rows. CBR and reordered
pictures conflict with the original rows above. VBR uses twice the target as the peak
and one second of peak buffering. The 5% video size guard still applies
to both modes, using the existing estimate for quality jobs. A miss
aborts publication, including undershoot on static material.

The host passes only the validated suffix as `--encode-mode=lp7-cqp`
or its counterpart. The provider filters the advertised profiles and
controls, then checks the same row again before starting an encoder.
The optional `requested_mode` field on `encode.opened` must match that
suffix. The host checks the provider, profile, depth, rate request,
geometry, cadence and key interval. The original rows require zero
reorder and three checked probe packets plus delay. CQP also requires the existing [slice checks](astra20-cqp-roi.md)
on both probe and movie. A receipt records requested switches. It cannot
confirm the driver, clock, effective preset or physical execution.
Pre-input refusal permits fallback. A movie failure after input is terminal.

## One reordered B picture in tuned VBR

Use a separate selector per comparison run. Keep both environment rate
and B-frame overrides unset. An explicit zero B-frame override conflicts
with B1. Compare each B1 selector with the same preset minus `b1-`.

```text
--format h264 --bitrate 12000 --video-helper amf-b1-speed-vbr=/absolute/path/to/hwencode-provider
--format hevc --profile main10 --rate-control bitrate --bitrate 18000 --video-helper qsv-b1-lp7-vbr=/absolute/path/to/hwencode-provider
```

This works through the same pinned process bridge on Linux and Windows.
All three AMF presets and both QSV power settings at levels 1 through 7
are candidates. H.264 High and HEVC Main or Main10 need a positive
bitrate and a key interval of at least three. CQP, cloned probes and
held-surface replay have separate contracts. AMF switches usage to
transcoding, so its comparison also measures that change. QSV keeps
depth four. [AMD documents parameter precedence](https://github.com/GPUOpen-LibrariesAndSDKs/AMF/wiki/AMF-Encoder-Settings-and-Tuning-in-FFmpeg).
A successful command alone cannot establish B-picture use.

The provider sends twelve moving inputs and checks four packets. Its
`b1_probe` array contains four triples of presentation index, signed
decode index and base64 sample in decode order. The aggregate decoded
payload limit is 512 KiB. Oversized evidence refuses admission. The
remaining eight buffered inputs must still drain normally. The host
binds that evidence to the provider, preset, format, dimensions, rate,
interval, decode lead, delay, and exact VBR target, peak and buffer.
It parses the complete samples against the movie configuration.

| Header in decode order | Presentation index | Decode index |
| --- | ---: | ---: |
| IDR | 0 | −1 |
| Future P anchor | 2 | 0 |
| B | 1 | 1 |
| Forced IDR | 3 | 2 |

The movie starts on its own IDR. A single-slice B must have zero
composition offset, an IDR one frame, and a P one or two frames.
The existing permutation, boundary, terminal count and 5% video size
checks remain active. At drain, read the actual count of reordered B
pictures in the movie separately from the probe. A short or adaptive
movie may have zero. Exclude such runs from claims of B-picture gains.

The receipt separates requested peak and buffer from observed sample
bytes, mean bitrate, slice QP range and the largest rolling decode-order
payload rate. The window has ceil(fps) pictures, uses their exact duration
and is omitted for shorter movies. At 30000/1001, 30 pictures span
1.001 seconds. The rate excludes audio, container overhead and preroll.
A window peak can exceed a configured rate without proving a VBV violation.
None of these observations identifies an effective driver control, or
proves decoded quality, energy savings or faster encoding.

## Reuse of live inputs and partial uploads

Ordinary and tuned AMF/QSV exports use the
[negotiated capabilities](../video-helper-protocol.md) by default. The
host requires a compatible surface format and repeat support for the
selected device, profile, depth, colour and rate control. The held-GOP
experiment stays separate. Unshared submissions interrupt comparison.

| Shared movie input | Default when negotiated |
| --- | --- |
| Owned NV12 or P010LE | Repeat the same allocation. For distinct live allocations, check the layout and sample five regions to reject likely motion. Compare all bytes for equality or compute exact changes with `surface_patch_v1`. |
| Mapped GPU surface | Repeat only the same live allocation. The exporter never keeps a mapping alive for the next tick. |
| Native 8-bit or Main10 planes | With `planar_repeat_v1`, repeat the same allocation or identical Y, U and V planes. The helper already packed the first input. Each repeat skips exchange payload and repacking. |

Weak references expire when the producer drops the picture. Expiry,
layout changes and unsupported operations fall back to full uploads.
Probes only reject candidates. After an expensive failed comparison,
skip seven comparison attempts while continuing to recognize identical
allocations. Older helpers can still accept negotiated surface repeats.

For a full-upload control, set `EFFECTCRAFT_RETAIN_SURFACE=0` and leave
`EFFECTCRAFT_AMF_QSV_PATCH` unset. To keep repeats but disable sparse
updates, set only `EFFECTCRAFT_AMF_QSV_PATCH=0`.

### Optional retained baseline

Set only `EFFECTCRAFT_AMF_QSV_PATCH=1` to compare across expired render
windows when the helper advertises patch support. Compare the same
selector with both switches unset to isolate the cost of retention.

The shared movie submission path accepts both CPU and GPU pictures, even
for a two-frame export. It compares the finished output after compositing
and any resize. Nested content uses the same boundary. A renderer may
return three planes despite a request for a packed hardware surface.
In this case the exporter performs the helper's packing step on the
existing codes, preserving the original 8-bit or deep render conversion.
NV12 has luma followed by U/V pairs. P010LE shifts each validated
ten-bit code left six places and stores little-endian words. The helper
receives a surface request. Sending the original planes instead breaks
the surface patch chain.

The exporter recognizes the same immutable planar allocation by weak
identity. Fresh planes are compared directly against the previous
surface before packing. Equal planes need no second buffer. A changed
planar picture can require a second, temporarily budgeted surface.
If the exporter cannot reserve that memory, it sends the original planes.
Mapped GPU input and oversized vectors are compared in place. Only a new
baseline needs a tight copy, after releasing the previous surface.
The comparison never retains a GPU mapping.

The exporter keeps one immutable owned surface, subject to a 32 MiB cap
and active memory credits. It compares consecutive packed NV12 or P010LE
pictures with the same source layout. A new allocation containing the
same bytes qualifies for a normal repeat. For different bytes, compare
all 4096-byte blocks including the short tail and coalesce adjacent
changed blocks. More than 128 runs or more than one quarter of the input
changed at block granularity triggers an ordinary full upload. This
bounds scattered writes and permits early exit on dense changes.

The helper applies the replacement ranges to the exact allocation
returned by the pipe writer. The rest of the current slot is ignored.
Every display tick still sends one complete input to the encoder.
No pixel conversion, quantization, timestamps or encoder settings change.
The log counts actual input-slot payload and saved bytes from partial
uploads. Count retained submissions separately. The receipt also reports
planar packings, baseline copies and declined pictures when they occur.
The byte figures exclude that staging work, metadata, compares, pipe
writes, uploads to the device and compressed output.

For a hypothetical 60-picture UHD NV12 sequence with 128 changed blocks
in each picture after the first, the original exchange payload is
746,496,000 bytes. One full input plus 59 × 524,288 bytes gives
43,374,592 bytes, about 17.2× less traffic on that link. This is arithmetic
only. It requires sparse changes and says nothing about wall time. The
comparison reads both full surfaces on a sparse hit. Extra CPU reads,
seeks or retained memory could make the export slower.

Falsify by comparing every reconstructed input byte against full uploads
across a one-frame pulse and its reversal, chroma-only changes, a dense
cut, alternating stale slots, odd final block lengths in **words**, planar
interruptions and Main10 low-bit changes. Include the first full frame,
declined patches, slot waits and drain in timing. Reject on any difference
in packed input, lost frame, stuck slot or increased end-to-end time.

## Falsification plan

Compare `qsv-lp7` against `qsv-lp7-vbr` with identical VBR to isolate
queue depth. Compare lp and std at the same depth and level to test
power selection. Sweep the three AMF presets with fixed usage. Keep
the software export and plain provider as separate controls. A tenfold
whole-job gain requires more than 90% of baseline wall time to be
removable. Routing a former software fallback to a media engine is a
candidate. Changing the queue alone cannot remove rendering time.

| Regime | What would disprove a win |
| --- | --- |
| Short demo | Startup, upload and preroll outweigh any savings |
| Static titles and cut cards | Budget undershoot or ringing at text edges |
| Moving graphics | Missed IDR, broken seeking or degraded transitions |
| Footage and grain | Bitrate overshoot or worse worst-frame quality at comparable bytes |
| Heavy compositions | Rendering dominates end-to-end timing |
| Sustained 4K | Surface pressure, packet limits or delayed output erase the gain |
| Main10 | P010 truncation, incorrect colour or QP drift |
| Alpha and odd input | Acceptance of non-RGB output or odd dimensions at the bridge boundary |

Measure from invocation through publication with matched audio and warm
and cold runs. Count refusals, fallback, failed drains and size misses
separately. Decode every successful movie independently, check timing,
seeks, colour, depth and luma/chroma quality at overlapping byte counts.
Reject promotion on correctness loss, worst-regime regression, or no
repeatable whole-job advantage. Measure joules per completed job before
making any energy claim.

## Optional single-input preroll

Insert `clone-` immediately before the preset, for example
`--video-helper qsv-clone-lp7-cqp=/absolute/path/to/hwencode-provider`
or `amf-clone-speed-vbr` with the same path. Keep the original selector
as the paired control. Only the AMF and QSV rows above qualify.

The helper writes one black NV12 or P010 picture. The installed
[FFmpeg tpad filter](https://ffmpeg.org/ffmpeg-filters.html#tpad)
adds ten copies at the start, before [QSV upload](https://ffmpeg.org/ffmpeg-filters.html#hwupload).
The encoder still gets eleven preroll pictures. The first write permits
only that prefix of output. Subsequent writes permit one picture each.
No motion probe, reordered session or other provider uses this filter.

The exact requested mode and `probe_inputs: 1` must come back at open.
`probe_frames` counts the expanded prefix. Three packets including two
IDRs are checked before movie submission. The remaining eight are checked
and discarded as the pipeline drains. The movie still starts on its own
IDR, with timestamp zero after removing the whole prefix. A missing
filter, blocked preroll or inconsistent receipt can cause pre-input
refusal. A bad movie boundary, missing packet or extra tail fails the job.

| Tight input | Eleven direct writes | One write | Bytes avoided per open |
| --- | ---: | ---: | ---: |
| 1920×1080 NV12 | 34,214,400 | 3,110,400 | 31,104,000 |
| 3840×2160 NV12 | 136,857,600 | 12,441,600 | 124,416,000 |
| 3840×2160 P010 | 273,715,200 | 24,883,200 | 248,832,000 |

These are calculated payload sizes for the helper-to-encoder pipe.
With N movie pictures its total byte ratio is (N + 11) / (N + 1).
Even a one-picture movie therefore reaches only 6× on this link.
The filter still feeds all device uploads and all encoder work.
Reject an end-to-end 10× prediction from this change alone.

A standalone FFmpeg 9.1 rawvideo pipe experiment at 128×128 compared
the direct and cloned prefixes at 24, 30000/1001, 60000/1001 and 240 fps
in both layouts. With stdin held open, all eleven framecrc rows arrived
before any movie data. Three distinct movie inputs followed. All
timestamps, durations and packet checksums matched across the two paths.
This covers filter semantics only. Driver latency, encoder output,
quality and whole-job speed remain unmeasured. Recheck on each target
installation, including whether output appears before another input is
needed, and include refused attempts in short-job timings.

## Skip encoder submissions during an immutable hold

Insert `hold-` before an AMF or QSV preset in a fixed-QP trial, for example
`qsv-hold-lp7-cqp` or `amf-hold-speed-cqp`. Use HEVC Main or Main10 and
a key interval from 2 through 240. Keep the original bitrate fallback
and project quality. This trial cannot be combined with `clone-` or VBR.
Compare against the same selector without `hold-`, with
`EFFECTCRAFT_RETAIN_SURFACE=1` in both runs to isolate encoder work.
The trial itself enables retained input. No helper protocol change is needed.

The ordinary repeat request avoids a host upload while the encoder still
processes each frame. The trial can skip that request too. It requires
consecutive submissions of the same immutable semiplanar allocation.
A fresh upload, planar picture or change of allocation ends the hold.
There is no image similarity threshold, hash match or cross-job cache.

[HEVC random access in RFC 7798](https://www.rfc-editor.org/rfc/rfc7798.html#section-1.1.2)
distinguishes IDR boundaries from open-GOP access points. The host collects
one complete group beginning with an IDR and waits for an actual second
IDR before replay. It admits one base-layer IDR or TRAIL slice per sample
with an optional leading delimiter. Extra data such as timing SEI, a
discard-prior flag, or more than 8 MiB of group and parked packet payload
prevents that splice. The verified fixed-QP session has zero reorder.

The second IDR and any following packets in that reply batch stay pending.
Every new repeat takes one packet from the first group, starting at its IDR
and cycling in decode order. On a change or flush, release the pending IDR
first, even halfway through a cycle. All submitted pictures behind it at
the moment replay started had the same input. The helper keeps its own
physical clock. Check each physical timestamp before shifting by the exact
number of added samples. Movie timestamps advance in the original rational
time base. The frame count, slice checks, key interval and 5% byte guard
cover the resulting movie, including replay. A static image can easily
undershoot that budget and fail publication.

The final receipt reports the subset of retained frames that avoided an
encoder submission. Never add that subset to the retained total. For a
movie with N frames and R replayed, the submission ratio including preroll
is (N + 11) / (N − R + 11). Count declined sessions and failed exports
separately. No throughput, quality or successful admission is established.

| Illustrative input | Key interval | Replayed | Submission ratio |
| --- | ---: | ---: | ---: |
| 600-frame still | 30 | 560 | 11.98× |
| 600-frame still | 60 | 530 | 7.54× |
| 180 frames with a 126-frame hold starting at 27 | 30 | 83 | 1.77× |
| Same hold | 60 | 23 | 1.14× |
| 300 distinct frames | 30 | 0 | 1.00× |

These are queue calculations assuming a clean IDR every interval, eight
frames of lag, replies in pairs, perfect surface retention and no other
refusals. The still is a positive control. Even there, reaching 10× wall
speed at 11.98× fewer submissions would require over 98% of baseline time
to scale with submissions, before accounting for the cost of replay.

For device validation, include a one-frame pulse between long holds, cuts
at every phase of replay, a mid-cycle end, fractional frame rates and
nonrepeating audio. Decode and seek from every inserted and resumed IDR.
Compare each held reconstruction against its corresponding original group
sample, then check the transition frame and audio alignment. Reject stale
pixels, a dropped pulse, timestamp drift, byte-budget failure or a quality
regression. Measure through publication, including startup and drain.

## Overlap an owned movie write with the next exchange read

Set `EFFECTCRAFT_AMF_QSV_OVERLAP=1` in the process launching a tuned
AMF or QSV provider. Leave it unset for the serial control. This trial
does not change encoder options or the live probe. It can run with
ordinary planar frames, packed surfaces, repeats and patches. It is
independent of the host patch switch.

A slot can be returned once the provider has read and validated its
input into owned memory and delivered all packets due. One raw write
may still be running. If the next input arrives first, a full upload
can use a second allocation while the writer finishes. The spare is
lazy and limited to 32 MiB. At 3840 × 2160 its payload is 12,441,600
bytes for NV12 or 24,883,200 bytes for P010LE. Allocation refusal
serializes the read. A repeat or patch always takes back the preceding
writer allocation. Planar input invalidates surface retention.

Before starting another write or closing stdin, the provider collects
the pending result against its original deadline. A pipe error may
surface on the next request or flush and fails the job. Cancellation
can abandon the owned bytes. The writer still grants packet credits
only when it begins each write. Movie order, delayed packet limits,
B-picture checks and drain validation remain in force.

The [flush receipt](../video-helper-protocol.md) counts opportunities
for overlap. A read ahead means the prior acknowledgement was absent
at the poll. It could arrive before any useful work overlaps. Neither
that count nor the time waiting for acknowledgements measures device
utilization. Compare paired wall times including open, drain and mux,
peak resident memory, host slot waits and exact raw encoder input bytes.
Two equal serial stages perfectly overlapped give at most 2× on those
stages. No throughput gain has been measured.

| Regime | Attempt to disprove a gain or break equivalence |
| --- | --- |
| Demo, title, cards | Alternate full surfaces, repeats and sparse changes in both slots. Include one-frame jobs, reversals and cuts. |
| Moving graphics, footage | Compare dense NV12 and planar uploads. Include grain, B1 reordering, forced cuts and a slow writer. |
| Heavy effects | Track ready writes and end-to-end time with matte and blur. Rendering can hide every write. |
| 4K and 10-bit | Compare every P010 word including chroma and padding. Force a final write failure and reject any published result. |
| Alpha or odd dimensions | Preserve existing eligibility and refusal behavior. This path admits no new formats. |

Reject the trial for any changed raw byte, lost or reordered presentation
time, missed failure, excessive memory growth or absent end-to-end gain.
