# H99 CPU mezzanine experiment

Run from this directory with NumPy and an FFmpeg binary supporting liboapv,
APV decode, prores_ks and MOV. Set TMPDIR to a writable volume with room for
one clip. No EffectCraft settings or delivery files change.

```sh
python3 -B -m unittest test_apv_cache
python3 -B apv_probe.py /path/to/ffmpeg
python3 -B apv_probe.py /path/to/ffmpeg --scene gradient --qp 10 --repeat 5
```

The native QP 24 probe counts sample changes in decoded 10-bit alpha.
Any error disqualifies that native path. The paired experiment instead stores
each alpha plane independently as constant, raw or deflated bytes and verifies
every sample. Both arms charge for the tagged records and MOV, excluding
in-memory object and index overhead. Color is lossy. No use for exact renders.

Each JSON point measures one clip. Null QP denotes ProRes 4444. Alternating
sweep direction reduces order effects. Times are median seconds including
helper startup, pipes, temporary MOV write and readback, and sidecar processing.
Read starts from memory. Total is the median of paired sums. The ten-read
estimate combines separate medians and assumes full sequential reads.

Only compare points with pooled 10-bit YUV MSE no higher than baseline
and total payload at most 105% of baseline. Slower matched round trips fail.
A candidate still needs 1.30× writes, 4K30 reads and real project validation.
Unmatched scenes give no speed evidence. Synthetic gradients, moving edges,
grain and noise stress different failure modes. The default tiny clips are
smoke tests sensitive to startup and host load. No hardware, cold export,
cuts-only, PNG or multigeneration claims.
