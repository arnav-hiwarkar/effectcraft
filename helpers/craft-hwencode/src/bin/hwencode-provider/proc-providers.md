# Lane 10 · Linux H.264 provider experiment

Hypothesis, unmeasured. A sustained, explicit hardware session may recover CPU time on
encode-bound jobs at the price of a probe, frame copies and two process boundaries.
Measure wall time from launch through publication, CPU time, peak combined RSS and
worst-frame luma and chroma loss at matched video bytes on each device. Compare short
clips and sustained 1080p and 4K exports to the ordinary software path. Reject promotion
without a repeatable wall-time gain on long encode-bound clips at comparable quality.

The host requires a live session before it accepts a matching API. It unlinks the
exchange file immediately after hello, reserves drain space from declared delay and
validates avcC and slice headers itself. An encoder listing proves none of this.
Use the same session to encode disposable black pictures and demand a fresh IDR at
the real boundary. Require packet timing and byte counts alongside Annex B. A pipe
can fill in either direction. Read independently, bound both credits, close input,
consume both outputs to EOF and require a successful exit before final acknowledgement.

Kill on any swapped or missing frame, bad seek or decode, wrong parameter sets, depth,
colour or timing, a software provider substitution, or a corrupt destination. Inject
short reads, changing parameter sets, delayed output, an oversized IDR, bad checksums,
extra packets, a stalled writer or reader, exit failure after final output and cancel
during drain. Reject leaks, hangs or memory growth with clip duration. Check probe
state contamination of bitrate and first-GOP quality separately. No runs yet.
