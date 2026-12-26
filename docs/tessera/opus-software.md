# Installed software encoders in the export

Source only. Nothing here was compiled, run or measured. Base `2aae4487b`.

## What it does

`effectcraft-cli render` can name an encoder program the operator installed. Linux only, off unless
named, never found or downloaded:

    --video-helper svt-av1=/opt/svt/bin/SvtAv1EncApp            AV1 in MP4
    --video-helper aom-av1@sha256:HEX=/usr/bin/aomenc           AV1 in MP4, pinned program
    --video-helper aom-av1-rt10@sha256:HEX=/usr/bin/aomenc      AV1 in MP4, realtime 10
    --video-helper aom-av1-good6@sha256:HEX=/usr/bin/aomenc     AV1 in MP4, good 6
    --video-helper kvazaar=/usr/bin/kvazaar                     HEVC in MP4
    --video-helper kvazaar-intra@sha256:HEX=/usr/bin/kvazaar    HEVC all-intra bitrate proxies
    --video-helper kvazaar-holds@sha256:HEX=/usr/bin/kvazaar    HEVC fixed-QP held frames

The original `aom-av1` requests realtime 8. The two additional recipes change
only the [usage and speed](https://manpages.debian.org/trixie/aom-tools/aomenc.1.en.html).
All three request one-pass CBR with zero lag, row threading and the same
tile layout. Good 6 trades search time for potential coding efficiency
within the same low-delay contract. Realtime 10 tests whether faster
search saves time after charging the pipes and trial. Neither is a default.
The log identifies the requested mode. See the [separate BD comparisons](software-bd.md).

See [parallel HEVC](hevc-parallel.md) for the opt-in wavefront and tile recipes and their decode checks.

The file must have the encoder's own name, be a native executable, and not be writable by a group or
others. It goes through the same boundary as the hardware helpers (`HardwareVideo`), so the export
checks each sample, keeps the old file until the new one is whole, and says in the render log which
encoder ran, or why the built-in one ran instead.

Before the first frame a trial of at most 10 small-content frames runs with the same size, rate and
rate control and a short key frame distance. It gives the `av1C` or `hvcC` record, and refuses a build
that rejects an option, puts key frames too far apart, or makes another size, depth, colour or
profile. After the first frame there is no way back: a failure ends the export and keeps the old file.

For libaom and Kvazaar, a movie ending within one key period probes only its first one or two
picture positions at the requested period. Kvazaar's live parameter sets must match the trial
before the host removes them from MP4 samples. The [offline BD-rate gate](software-bd.md) compares
these two providers with their same-build baselines using the stricter software trial budget.

## Faults of the earlier recipes, found in the encoders' manuals

- No recipe passed the key frame distance, so an export would have broken off at the first key frame
  the user's setting asks for.
- Kvazaar sends its parameter sets once by default; the parser asks for them at every key picture.
- `aomenc`'s manual has no `--color-range`. It is gone; the stream's own range flag is checked.

## Declined, with the reason in the log

Only [kvazaar-holds](software-bd.md#fixed-qp-held-titles-and-cards) takes constant quality.
The other recipes need a bitrate. Both pinned all-intra recipes require a key interval of one.

All decline 10-bit, alpha, fields, other colours than Rec. 709, odd or very large or small
pictures, explicit levels, WebM, writing to memory. H.264 (no encoder here makes it).

## Hypothesis and what would refute it

SVT-AV1 preset 10 used 3.56× and libaom 2.37× less CPU than the built-in AV1 encoder in lab samples
that did not match quality. The hypothesis is a whole-export gain that is left at equal quality.
Refuted, and to be removed, if over all ten scene classes the geometric mean is below 1.5×, any scene
is slower than today, or BD-rate is above +2% on average or +5% in any scene. Count the trial, the
process start and the copy of each frame. A fallback is not a win.

## Open

- The trial costs a process start and a few frames on each export. For short movies that can cost
  more than the encoder saves.
- Rate control is only asked for. The size is not checked against the request.
- Each frame is copied once more than the adapter's in-place ring would need.
- Constant quality needs measured tables per encoder build; without them it stays declined.
- Licences: SVT-AV1 (BSD-3-Clause-Clear) needs a merged RFC before it may be bundled. Nothing is.
