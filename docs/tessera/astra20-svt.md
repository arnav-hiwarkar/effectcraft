# SVT shared input experiment

## Before code

Base b3ea0f47c. The installed SVT CLI already runs a P10 trial, checks
IVF and goes through the host's MP4 sample checks. Arena 6 recycles two
buffers inside Rust. Neither gets pictures across processes in shared
memory. Retain both routes. The integration branch also has a separate
AV1 peak-rate match fix at 098462fc1. Do not duplicate it here.

**Hypothesis.** A pinned Linux sidecar reading tight I420 from a bounded
shared-memory ring can save the owned-frame clone and raw stdin traffic.
SVT P4, P6, P8 and P10 may trade rate for throughput differently on long
encoder-bound AV1 movies. A cheap render and many idle cores are the best
case for a large gain. For 10×, even a free encoder loses if the exposed
non-encoder work takes over 10% of today's cold export. Test that first
with the same render, transport, audio and publication costs.

**Try to disprove it.** Withhold packets beyond ring depth. Consume slots
independently, wrap several times, then replay an old release. Check for
corrupt input, deadlock, unbounded output and stale acknowledgements.
Reject on early exit, partial output, reordered timestamps, missing EOS,
wrong colour, depth, configuration or key distance, or prior-file damage.
A 4K IPC tax above 10% compared with the same encoder on the same planes
is a reason to keep this in the lab.

**Ship gate per build and preset.** Measure whole-export wall including
trial through durable publish against the current native encoder. Require
at least 1.5× geometric mean across the corpus, no scene below 0.9×,
BD-rate at most +2% overall and +5% worst scene for each of Y, U and V.
Require at least four overlapping rate points, independent decode, seek,
metadata, audio and fault evidence. A missing class, fallback presented
as a speedup or unmeasured recipe cannot pass. No automatic promotion.

Exercise demo, title, cards and motion, long motion, decoded footage,
heavy effects and 4K including short movies. Look for spawn costs on
short titles, render contention on heavy scenes, and bandwidth or memory
losses on UHD. Alpha, 10-bit and odd geometry are refusal controls. They
must retain their semantics on the ordinary route and never enter the
speed average. No measurements or local builds in this lane.
