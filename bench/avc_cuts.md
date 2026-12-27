# H08 retained AVC cut screen

Run `python3 bench/avc_cuts.py` with Python 3.11+ and locally installed
FFmpeg and ffprobe with libx264. Repeat with `--size 160x90` to stress
startup costs and bridge quality. Run unit controls with
`python3 -m unittest discover -s bench -p test_avc_cuts.py`.

This offline experiment generates its own temporary testsrc2 video. No
media, helper binaries or codecs are distributed. It measures FFmpeg
software delivery from an existing capture. It does not exercise EffectCraft
or authorize any camera files. No app default changes.

The controlled capture uses 30 fps, one-second closed groups, no B pictures,
a fixed encoder recipe and no audio. Play seconds [7,12) then [1,6).
The aligned arm copies both ranges. The trimmed arm drops six frames from
the first range, encodes 24, then copies nine groups. The short control
counts 15-frame shots independently without joining across edits. Its
coverage is geometric only. These workloads cannot estimate real-job prevalence.

Each of three alternating pairs compares a fresh decode and encode to a
copy delivery. Wall seconds include edit-list creation, process startup,
mux and close. Copy pays a full source digest and, for a trim, head encode
and sample-description preflight. No bitstream conversion or parameter
repair. Capture plus indexing is separate. Linux RSS is the maximum child
high-water mark across the entire probe, including verification.

Postflight outside timing checks clocks and group starts, copied packet
and picture hashes, independent head decode and seeks at the copy start
and reorder. The first trim pair compares both outputs against the decoded
source for every fresh head frame plus the first copied picture. A worst
loss above 0.5 dB vetoes the bridge even if fast. Any mismatch aborts the
report. Require at least 20% eligible frames and 1.2× median paired speed
before further study. Inspect output bytes separately. No equal-size or
whole-app speed inference follows from this probe.
