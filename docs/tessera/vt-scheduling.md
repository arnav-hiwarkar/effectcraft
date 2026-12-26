# VideoToolbox session scheduling

**Unmeasured.** The policy limits competing sessions. Its effect on whole
exports depends on rendering, startup, the actual hardware and the cost of
a fallback.

## Admission and ownership

External MP4 already runs one continuous stream. Opening several independent
movies used to bypass that constraint. The host reserves one video engine
across H.264 High, HEVC Main and HEVC Main10, including exact rate trials.
Pinned VT jobs reserve before starting the helper. An unpinned adapter can
identify VT only after discovery and reserves before opening that device.
A busy engine declines immediately so a nested export cannot block its parent.
Any enabled process resource limits still apply.

The standalone Mac helper also takes a nonblocking exclusive file lock on
`~/Library/Application Support/EffectCraft/vt-video.lock`. This coordinates
updated helpers sharing the same home directory. Other applications, other
users and older helpers can still run sessions. The empty file persists.
Removing a live lock file can let two helpers lock different inodes.

Discovery holds the lock across the serial disposable trials and releases it
before returning capabilities. A busy or inaccessible lock yields no devices.
For a pinned legacy job the host supplies `EFFECTCRAFT_VT_PROBE_PROFILE`
as `high`, `main` or `main10`, reducing three candidate trials to one.
An absent or unknown hint keeps full discovery. Exact mode uses its own
profile. The hint cannot replace a live hardware check.

Open reacquires the lock before any fresh trial, then holds it through the
live session including drain and invalidation. Losing the race returns a
transient encoder refusal. The host can try another provider or the original
software request before input. Once input has been dispatched the existing
failure rules apply. Killing the process closes its descriptor. A helper
cannot open a second session while a job is active.

## Feeding the encoder

With overlap admitted, render frame zero alone and submit it while the next
batch renders. This starts the first IDR earlier, even for a clip that fits
in one render window. Keep the existing single ready batch, original audio
boundaries, render and memory caps, and one ordered submission lane.
On eligible GPU runs the following pictures instead use the existing
one-picture mapped-plane channel. Deferred readbacks, denied overlap and
a single worker retain serial scheduling. The helper's asynchronous depth,
exchange slots and [rate checks](proc-vt-intent.md) remain independent.

## Exchange capacity at high resolution

The bounded host normally requests two transport slots. If two aligned
slots plus the estimated drain exceed the exchange budget, the host asks
VT for one slot. It uses the child process's queue setting for planning
only. After open, the host reserves a separate region for the reported
delay plus one full output slot. A larger actual delay can still cause a
refusal before dispatch. No output slot overlaps a picture or another slot.

The helper copies each fresh input into its own pixel buffer before
acknowledging the frame. The single exchange slot can then receive the
next picture while the encoder still owes packets. This costs an
acknowledgement before each new upload. The VT queue depth and its memory
limits stay unchanged.

For a calibrated scalar with an enforced one-second peak, every individual
packet must fit within that peak. The host caps the usual per-slot output
allowance at that many bytes. At least one legal packet can fit on each
reply. Further delayed packets have the same full drain allowance per
picture. Average requests, offline QP jobs and uncapped points retain the
ordinary output size. Readback and rolling byte checks still apply.

For 7680×4320 P010LE an input takes 99,532,800 bytes. The ordinary output
allowance is 24,883,200 bytes. At delay four the following file sizes
include the five-output drain and slot alignment.

| Layout | Exchange bytes | Fits 256 MiB |
| --- | ---: | --- |
| Two ordinary slots | 373,248,000 | No |
| One ordinary slot | 248,832,000 | Yes |
| Two slots with a 20 Mbit/s scalar peak | 216,565,664 | Yes |

These are calculated sizes. The peak is an illustration, not a recommended
quality setting. Auto depth independently requires two active pictures
within 128 MiB and will still refuse this geometry. Hardware support,
encoder memory, software fallback and complete export times need separate
measurement. Compare the debug exchange log with the selected provider,
actual delay, host waits and final packet and quality receipts.

## Equal pictures

When the VT helper advertises both the requested surface format and
`repeat_surface`, the host reuses identical consecutive inputs by default.
Set `EFFECTCRAFT_RETAIN_SURFACE=0` to force full uploads for comparison.
The helper resubmits its last immutable CoreVideo buffer with the new
timestamp. Each tick still consumes a slot, reaches VT and participates in
the normal packet, keyframe, rate and drain checks.

The host can keep one owned packed input alive across streamed submissions
and batch boundaries by sharing its allocation. This requires a picture of
at most 32 MiB, exact storage capacity and available memory credits. A
reservation refusal leaves ordinary uploads and weak identity available.
The receipt reports whether the host budgeted a comparison picture.
The host never pins or scans a GPU mapping to detect a hold. A live lease
can repeat by allocation identity.

With this budget, accelerated VT jobs can request one tight owned GPU
readback in place of three host planes. The GPU releases the slot before
handoff and counts the copy in host traffic. A declined request falls back
to planar acceleration for that picture. This selection excludes resize,
persistent packet tracking and 8-bpc projects converted to Main10.
Set `EFFECTCRAFT_GPU_SURFACE_LEASE=0` for the ordinary planar GPU route
or `1` to request live mappings on supported inputs.

For distinct owned inputs the packing and all bytes must match. Five small
probes and the last changed 16 KiB block can reject motion early. A hold
can start on the very next tick after an edit. A switch to planar input,
an expired weak identity or a declined repeat requires fresh input.

The receipt counts repeats and identifies those requiring a full comparison.
Ten consecutive equal pictures with a live predecessor at every step need one
full upload instead of ten. At UHD that would avoid 111,974,400 bytes of NV12
or 223,948,800 bytes of P010LE exchange input. The comparison itself reads
two buffers. This arithmetic excludes rendering, setup, output and encoding.
It predicts neither bandwidth nor elapsed time.

Compare the control and default on the same device, including fractional
frame-rate holds, independently allocated equal inputs, sparse chroma edits,
busy footage and a cut exactly at the batch boundary. Verify every decoded
picture and timestamp, video size guards, colour and depth. Count attempted
and accepted repeats separately from encoder throughput. For fresh Main10
inputs the host still checks every sample in bounded blocks before dispatch.
Test invalid bits at both ends of Y and UV and across the block boundary.
Reject a speed claim for any changed timing, missed edit, unverified helper,
fallback, or lack of a whole-export improvement.

## Probe design for video and ProRes

Apple lists [separate video and ProRes engines](https://support.apple.com/en-ie/121553)
and [models with multiple engines](https://support.apple.com/en-ie/122211).
These counts alone cannot establish independent throughput. EffectCraft's
current MOV ProRes encoder runs in software. It has no VT permit and cannot
demonstrate hardware ProRes concurrency.

1. Compare one session, sequential pairs and simultaneous pairs on each Mac.
   Use the pre-policy build for simultaneous video controls. Exercise H.264
   pairs, HEVC pairs, mixed H.264 and HEVC, and 8-bit with Main10. Compare
   two host jobs and two CLI processes with distinct output paths. Race hello
   against open, cancel during drain, kill a helper, and immediately reopen.
   Instrument trial and live session lifetimes, including invalidation.
2. For a future hardware probe use a separate native VT harness with hardware
   required and confirmed on each live session. Hold source planes in memory
   for the engine-only run. Measure ProRes alone, paired with itself, and
   paired with each video codec. Verify decoded frames, colour, depth, timing,
   key cadence and alpha where applicable. Reject silent software routing.
   Only consider a separate ProRes permit if both retain stable throughput
   and the pair finishes sooner than sequential runs on the same device.
3. Alternate at least five cold and warm paired trials. Record chip, OS,
   helper version, codec settings, hardware evidence, first dispatch, first
   packet, queue depth, wait time, peak process-tree memory, drain, total
   time through publication, delivered video bytes and decoded quality.
   Report fallback and refusal counts separately. Compare aggregate frames
   divided by the elapsed time for the whole pair, plus per-job latency.

Use demo and heavy composites to expose render stalls, titles and cards for
holds and underspend, moving graphics and footage for bursts and cuts, and
4K plus Main10 for memory pressure. Include very short clips, fractional
cadence with audio and delayed tails. Check that alpha-preserving and odd
geometry requests stay on compatible paths. Reject any timing, frame, colour,
quality or publication regression. A single-engine cap can lose throughput
on multi-engine Macs. Kill a performance claim if reduced concurrency,
fallback or startup work merely shifts cost elsewhere. No 10× gain is established.
