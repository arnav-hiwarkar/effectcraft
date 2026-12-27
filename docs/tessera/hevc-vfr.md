# Variable-duration HEVC holds

Set `EFFECTCRAFT_HEVC_VFR=1` before starting a native export. Use a strict CPU render, HEVC MP4, RGB and quality rate control. Check the finished encoder description for `VFR`, the number of IDR encodes, the number of video samples and the duration proof method. A completed HEVC job that took another path reports `variable durations requested but unused`. The progress count still covers every frame on the project timeline. The general exact-feature switch leaves this experiment off because it changes the bitstream.

## Where it applies

The planner visits each frame in the selected span. It can prove equality for a small generated stack of solids, supported shapes and fixed bundled titles, including eligible output resizes. It can ignore an independent audio-only layer when testing picture equality. It rejects expressions, active video inputs, unsupported effects, fields, render scaling, unsettled or GPU renderers and per-frame profiling. Both Main and Main10 can encode an 8-bit render.

A fixed crop, deep render, linked matte or Preserve Transparency takes the stricter whole-pose path. This keeps the positions of hidden providers and compares the stack before geometry changes. An attached hardware provider is eligible for software duration planning only after an explicit refusal at open, before any submission. A later failure cannot enable this path.

Planning needs at least eight frames per second, 8–65,536 timeline frames and an average of at least eight frames per pose. A refused plan uses the normal movie export. An admitted plan bypasses the constant-rate packet cache and checks each fresh picture's retained read record when present. An invalid access unit or lost render proof during writing fails the staged export.

### Returning pictures

A blinking title may alternate between two poses for unequal lengths of time. For at least 20 runs, the planner compares each run start with up to eight representative frames. It evaluates the representatives again in every comparison batch.

When an intro or insert exhausts the eight slots, [Misra–Gries counters](https://people.csail.mit.edu/moitra/docs/6854lec4.pdf#page=3) select frequent candidates. After any eviction the planner discards all provisional assignments and compares every run again with the surviving representatives. A run without a match gets a fresh encode. The packet cache requires at most one planned fresh encode per ten runs on average, counting both first occurrences and unmatched runs. A short intro can therefore coexist with a long recurring title. The extra comparison pass costs time on diverse material.

The writer retains verified independent IDRs within the smaller of 8 MiB and the job's cache budget. Each packet requires a memory reservation and is released after its last planned use. A refused reservation causes a fresh draw and encode on the next return. Each transition still has its own position and duration, including a single-frame interruption. To check this, the returning-pose regression compares all compressed samples and timestamps with retention admitted and refused.

## Playback contract

Each change starts an independently decodable IDR. A continued pose can reuse that access unit across multiple seek points. Each interval of at most one second starts and ends with a one-frame sample. A middle sample covers the remaining time. For example, a 24-frame hold at 24 fps uses three samples lasting 1, 22 and 1 ticks. Shorter intervals of one or two frames keep their original durations. Fractional rates use the rate numerator as the track clock and its denominator as the frame duration.

The [MP4 time-to-sample table](https://developer.apple.com/documentation/quicktime-file-format/time-to-sample_atom) carries those durations. There is no presentation reordering. The one-frame edges preserve the median cadence used by the importer. The final sample still lasts one frame. Audio mixing and the AAC edit use the original span. Applications that treat one compressed sample as one timeline frame can misinterpret VFR. Leave the experiment off for a required constant-rate delivery.

## Evidence required before enabling by default

The export regression in [vfr/tests.rs](../../crates/export/src/encode/vfr/tests.rs) exercises the track clock, AAC edit, fractional cadence, one-frame pulse, backward seeks, Main10 odd resize, dense refusal and cancellation. With ffprobe and an HEVC-capable FFmpeg available it also compares packet timestamps and decoded output on the original frame grid. Validate independent players at both edges of each cut and at the final frame. Compare cold and warm wall time, size and quality against the same quality setting with VFR off. Independent IDRs can cost more bytes than predictive coding. Encoder call counts alone cannot establish throughput.

### Planning fixed artwork and stepped transforms

For spans longer than two seek groups, the planner first validates the
generated layer schema. A fixed stack has at most two activity edges per
layer. The planner walks the actual output clock, rejects time overflow or
a backward sample, and classifies the first frame after each crossed edge.
Only adjacent equal picture classes join. A one-frame insert still has its
own exposure. For unmuted position and opacity keys at 100% stretch,
the planner also accepts segments with outgoing Hold interpolation. It
adds the layer start to each transition in checked tick arithmetic.
The first key already applies before its timestamp. Several transitions
between samples require one representative. Interpolation, an unproved
dependency or more than 64 sampled intervals sends the complete span back
to the sampled planner.

For a ten-minute static card at 30 fps, this changes the model from 600
classification batches to one. All 18,000 time checks, sample writes, audio
work and seek boundaries remain. That ratio concerns classification calls
only. Compare planning and end-to-end time separately. Reject on changed
samples, lost pulses, broken seeks or a regression on animated controls.
No combined timing has been measured.
