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
