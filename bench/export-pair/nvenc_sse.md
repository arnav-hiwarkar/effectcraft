# Simultaneous NVENC scenes (H100)

Run on one known multi-NVENC GPU with FFmpeg supporting hevc_nvenc,
split_encode_mode and libvmaf, ffprobe, NumPy and the existing main10-bd
reducer. Record GPU model, driver and physical engine count beside the
receipt. Use a quiet machine and local scratch with room for the reference,
two movies, elementary streams and decoded I420. Set TMPDIR accordingly.

For a 1,800-frame limited-range BT.709 8-bit planar I420 render at 30 fps,
with verified shot starts at zero-based frames 450, 900 and 1350, run

```sh
python3 nvenc_sse.py mixed.i420 /path/to/main10-bd mixed-2.jsonl \
  --case mixed --size 1920 1080 --cuts 450 900 1350 --workers 2 \
  --kbps 2000 4000 8000 16000
```

Repeat with three workers and a fresh receipt. Use real shot starts from
the edit list. Do not label arbitrary boundaries as cuts. Cover the existing
hardware corpus content classes with these multi-shot timelines.

| HW case | Shot lengths in frames | What it challenges |
| --- | --- | --- |
| title, cards, moving, footage | 450 each | balanced scheduling |
| moving4k, cards4k, footage4k | 600 each | UHD bandwidth, scale rates 4× |
| footage, title, heavy | 1620, 90, 90 | dominant shot |
| alternating cards and footage | 12 × 15 | launch overhead and RC resets |
| moving, heavy, title, footage | 121, 119, 241, 239 | cuts near GOP boundaries |

The modelled bound assumes uniform frame cost and free startup. With a
90% dominant shot even unlimited workers only reach 1.11× in that model.
Concurrency does not prove physical engine occupancy. Inspect device
telemetry separately. The benchmark measures fresh-process HW encode
through MP4 mux, including raw reads and candidate joining. Input hashing
can warm the filesystem cache. Cold full export, iterative reuse, cuts-only
packet copy and PNG are outside this measurement.

Five ABBA blocks per rate compare a continuous session forcing IDRs at
the same cuts against a fresh session per scene. Both disable B pictures
and split frames. Independent rate control can change bytes. Only a
complete receipt is usable. Check per-frame VMAF around joins before
promotion. The automatic screen requires at least 1.30× median speed at
each target and at least 1.30× mean and worst speed over each common
quality interval. The receipt lists failing metrics in `slow_at_quality`.
Positive BD-rate on Y, U, V, mean VMAF or worst 5% VMAF also kills the
case. A candidate is
evidence for that case only. Missing hardware, unstable streams, mismatched
sync schedules and invalid curves give no positive verdict.

Each timing row hashes both Annex B and the muxed MP4. Repeated movies
must match within an arm and rate, including container metadata. Before
accepting a score the runner checks the retained MP4 hash before and after
scoring. A separate decode verifies packet and picture timestamps on the
30 Hz grid and keyframe positions against the timed sync schedule.
Per-scene rows use half-open frame ranges for MP4 packet bytes, luma SSE
and VMAF. Compare the last and first VMAF values across each join. These
are diagnostics. Aggregate BD-rate can still hide local losses, and a
sync flag alone does not prove independent decoding from a random seek.
