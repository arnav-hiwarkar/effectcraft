# Offline reordered AV1 trial

**Unmeasured.** Keep every existing helper on its strict packet path.
The Linux `reordered_av1_trial` planner needs a clean key followed by
two complete 16-picture groups. It refuses movies or key intervals
shorter than 33. It preserves a single group's requested spacing or
exercises a second key within 65 pictures for a longer movie.

Feed independent IVF outputs for that trial and the movie to
`inspect_reordered_av1`. Require the same returned AV1 configuration.
The IVF reader checks packet framing, count, local timestamps and key
positions. Export checks every frame's sequence and geometry plus
the refresh mask for each showable hidden inter frame. A repeat must
refer to such a slot in the current group. Frame IDs, film grain,
super-resolution, hidden keys, intra-only and switch frames are outside
this trial. A resilient inter with order hints conservatively forgets
old repeat slots. Syntax admission cannot establish decoder correctness.

For the operator test use a Linux host `av1_reorder` example binary and
FFmpeg with libsvtav1, trace_headers, libdav1d and libaom-av1.

```sh
python3 -B helpers/ffmpeg/check_reordered.py --ffmpeg /usr/bin/ffmpeg --driver /opt/bin/av1_reorder
```

The script generates a 320×192 test pattern at 30 fps. Require hidden
frames and repeats, matching 61-picture trial and 240-picture movie
configuration, rejection of truncation at every packet, and exact
frame hashes after MP4 remux and every key seek with both decoders.
Any mismatch holds the route. This exercise leaves production provider
selection, bitrate admission and hardware defaults unchanged.
