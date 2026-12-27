# H08 retained ProRes cut screen

Run `python3 -B bench/prores_cuts.py` with Python 3.11+, FFmpeg with
`prores_aw` and ffprobe. Use `--size 160x90` as a startup-cost control.
The script generates and removes its own silent 12-second 30 fps 422
donor. No media or codec ships with it.

The five edit lists reproduce the r0053 AVC census in presentation frames.
Here each list actually drives both deliveries. The montage partitions
the original timeline into adjacent half-second shots, so its 23 joins
stress input reopening without changing presentation order. The other
lists skip or reorder pictures. This measures a controlled cuts-only
workload with an existing compatible donor. It cannot estimate how often
a user has one.

For each job three alternating pairs compare single-thread software
re-encoding with packet copy. Both arms pay for edit-list construction,
process startup, input seeks, mux and file close. Each aggregate ratio
divides summed fresh seconds by summed copy seconds for one pair index.
The reported gain is the median of those three ratios. Capture is separate.
File sizes are per delivery. The retained source costs additional storage.

Both arms must produce the requested clock, frame count, sync samples and
profile. Outside timing, every copy must also preserve the complete sample
description, ordered packet hashes and decoded 10-bit picture hashes.
A deliberate one-frame slip after a cut must fail the packet check.
The reference is the selected donor pictures. Re-encoding is lossy.

This is an external transport experiment. It omits application import,
recipe validation, composition, audio and transaction costs. The temporary
source is trusted by construction. Never infer permission to copy arbitrary
imports from the codec tag or packet hashes alone. A changed sample
description disqualifies the output even when the payloads match.
