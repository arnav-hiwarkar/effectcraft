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

## Multi-cut stress test and eligibility

The third timed arm, `intercut`, alternates a speaker and inserts using
four source frame ranges [4,120), [248,300), [127,240), [312,360).
Only the **edit timing** represents that scenario. The pictures are still
testsrc2. Fresh delivery decodes from each preceding sync point and selects
the requested frames. Smart-cut independently encodes each partial head
and copies complete groups. Each pair reports verified copied frames.
Postflight seeks to each shot and copy start. Pair one reports the worst
per-frame PSNR loss at each head and checks the first copied picture is
exact. The quality veto covers both trimmed arms.

`modelled_mix` is a separate frame-weighted census of five scripted jobs.
Count every shot in the denominator, including declined jobs. `intact`
counts complete source groups before whole-job refusal. A partial tail
or a shot with no complete group refuses the whole job, even if other
shots would copy. `aligned_only` excludes all bridges. `including_bridge`
is the hypothetical coverage if experimental heads passed quality review.
Neither counts EffectCraft route hits. No bridge is enabled by this screen.

## Capture phase sensitivity

Run `python3 -B bench/avc_cuts.py --phase-census` for an aligned-only
screen. Seven scripted timelines cover selects, cutaways, replay, dialogue,
a one-frame ripple trim, half-second beats and jump cuts. Shift all source
ranges together by 0–29 frames to vary the capture clock without changing
the edit. A suffix is the shift in frames. These are correlated scenarios,
not 210 independent observations of editor behaviour.

Divide `admitted_frames` by `total_frames` for duration coverage under
uniform phase weighting. `intact_frames` includes stranded groups in
refused jobs. A partial head would need the bridge that failed the quality
gate, so this mode refuses it without encoding or moving any cut. Only
admitted jobs have paired measurements. The report cannot estimate wall
time for refused jobs or a mixed workload.
