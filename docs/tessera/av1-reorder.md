# Offline reordered AV1 trial

**Unmeasured.** Existing low-delay helpers keep their strict packet path.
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

## Explicit offline quality export

**Unmeasured, Linux, opt-in.** Select
`--video-helper svt-av1-offline@sha256:HEX=/opt/bin/SvtAv1EncApp` with
8-bit limited BT.709 AV1, `--rate-control quality --video-quality 70`,
at least 33 pictures and a key interval of at least 33. No discovery, automatic activation or shared
memory. The existing AV1 quality curve supplies the quantiser index.
Divide by four and round to the nearest integer for the requested CRF. For example quality 70
requests CRF 19. This setting cannot establish equal perceptual quality.

The pinned pipe requests preset 10, random access, three hierarchy
levels, zero lookahead, no overlays and closed refresh. The trial and
movie both stop if outstanding pipe pictures reach 32. A completed
trial transfers its checked sequence, geometry, clock and quality to
Export. Reset all repeat slots before the movie. Every live temporal
unit must match that sequence, the key schedule and local sample grid.
Declines before submission allow fallback. A failure after dispatch
aborts the staged movie. Check the receipt for selection, requested
CRF and peak outstanding pictures. Pipe occupancy includes scheduling
and buffering and cannot establish actual encoder memory consumption.

Before promotion require independent decoder agreement and key seeks,
60 or more 4K frames within the memory budget, at least 25% fewer bytes
by geometric mean at matched quality against low-delay SVT, no larger
scene, and a whole-export win against patched Craft. Report stock
0.27.1 separately. No result on those gates is claimed here.

For the offline CLI pipe the trial and live child must each report
the SVT library version, preset 10, tune, random access and requested
CRF. The host accepts at most 256 KiB of diagnostics per child and
retains sanitized settings only. A missing or incompatible banner
declines the trial or aborts an already dispatched movie. Treat these
fields as encoder reports. Lookahead, hierarchy, overlays and worker
settings remain requests. Independent quality evidence is still required.
