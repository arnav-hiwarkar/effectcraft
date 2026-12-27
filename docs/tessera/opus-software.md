# Installed software encoders in the export

See [pinned FFmpeg export](ffmpeg.md) for the separate libaom CLI and shared-memory routes.

Source only. Nothing here was compiled, run or measured. Base `2aae4487b`.

## What it does

`effectcraft-cli render` can name an encoder program the operator installed. Linux only, off unless
named, never found or downloaded:

    --video-helper svt-av1=/opt/svt/bin/SvtAv1EncApp            AV1 in MP4
    --video-helper aom-av1@sha256:HEX=/usr/bin/aomenc           AV1 in MP4, pinned program
    --video-helper aom-av1-rt10@sha256:HEX=/usr/bin/aomenc      AV1 in MP4, realtime 10
    --video-helper aom-av1-good6@sha256:HEX=/usr/bin/aomenc     AV1 in MP4, good 6
    --video-helper kvazaar=/usr/bin/kvazaar                     HEVC in MP4
    --video-helper kvazaar-screen@sha256:HEX=/usr/bin/kvazaar       HEVC screen graphics
    --video-helper kvazaar-screen-loop@sha256:HEX=/usr/bin/kvazaar  HEVC repeated closed groups
    --video-helper kvazaar-intra@sha256:HEX=/usr/bin/kvazaar    HEVC all-intra bitrate proxies
    --video-helper kvazaar-holds@sha256:HEX=/usr/bin/kvazaar    HEVC fixed-QP held frames

For simple titles and flat cards, [AV1 screen search](av1-screen.md) describes the
pinned `svt-av1-scene` experiment and how to compare it with ordinary P10.

The original `aom-av1` requests realtime 8. The two additional recipes change
only the [usage and speed](https://manpages.debian.org/trixie/aom-tools/aomenc.1.en.html).
All three request one-pass CBR with zero lag, row threading and the same
tile layout. Good 6 trades search time for potential coding efficiency
within the same low-delay contract. Realtime 10 tests whether faster
search saves time after charging the pipes and trial. Neither is a default.
The log identifies the requested mode. See the [separate BD comparisons](software-bd.md).

For an existing noisy shot, see the [pinned scene estimate](grain.md#estimating-grain-on-a-noisy-shot).

For screen graphics, match `--keyint` to the segment length. Read the
[screen segment constraints and measurements](software-bd.md#screen-graphics-and-closed-segments)
before trying loop reuse. The loop recipe can restart bitrate control.

For a new display texture on a clean master, see the separate
[pinned luma grain recipe](grain.md#adding-output-texture-to-a-clean-master).
It changes displayed pixels and must be requested explicitly.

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

## Screen content tuning

Experimental, Linux only, unmeasured. Replace HEX with the trusted
program's SHA-256. Select a single fixed recipe for a controlled export.

    --video-helper aom-av1-rt8-screen@sha256:HEX=/usr/bin/aomenc
    --video-helper aom-av1-rt10-screen@sha256:HEX=/usr/bin/aomenc
    --video-helper aom-av1-good6-screen@sha256:HEX=/usr/bin/aomenc
    --video-helper aom-av1-rt10-auto@sha256:HEX=/usr/bin/aomenc

The three fixed screen variants add `--tune-content=screen`,
`--enable-palette=1` and `--enable-intrabc=1` to the corresponding
realtime 8, realtime 10 and good 6 recipes. The
[aomenc manual](https://manpages.debian.org/trixie/aom-tools/aomenc.1.en.html)
already lists both tools as enabled by default. The content hint is the
intended change. Actual use depends on the installed build, speed and
picture. The log records requests. Output bytes may change.

The automatic variant keeps realtime 10. It uses the screen recipe for
a requested composition span containing only simple text, solids and
flat shapes. Motion of those graphics is allowed. Overlapping footage,
nested compositions, gradient paint, effects, masks, motion blur,
proxy use and uncertain or oversized graphs keep the default tune.
Selection happens once per export before trial and stays fixed through
drain. Split a mixed timeline into separate exports to tune each span.
Opening the helper without a composition uses the default tune.
This is a prediction from layer structure. It cannot certify the palette
of rendered pixels or guarantee a speedup. See the
[matched-speed comparison](software-bd.md#screen-content-experiment).

## Repeating one keyframe group with libaom

The experimental Linux route below targets exact loops or long holds.
Set the interval to the repeat length in frames, or a multiple of it.

    --video-helper aom-av1-rt10-loop@sha256:HEX=/usr/bin/aomenc --keyint 30

The executable pin is mandatory. The route requires at least two complete
groups, an interval of 2 to 300 frames and the normal 8-bit bitrate input.
It runs the same realtime 10 trial and ends its first live process at one
interval. The first sample carries a sequence header and a shown key, as
required for [AV1 random access in MP4](https://aomediacodec.github.io/av1-isobmff/).
The normal stream and mux checks apply to every emitted packet.

The host keeps at most 24 MiB for the input proof and 8 MiB of encoded
payload in the seed. With process or stage accounting enabled the host
reserves room before opening the trial, including up to another 8 MiB
for a replay batch. The caller drains after each submission. The rebuilt
prefix limit includes packets delayed until the final flush. The seed
bounds exclude frame and packet descriptors, live transport buffers and
mux output.

The host stores the first picture once. Each later plane shares that
base, stores changed 128-byte blocks with their offsets or uses a full
copy when smaller. Adjacent identical inputs share one entry. Two full
3840×2160 pictures fit. A repeating title with small moving elements
can fit many more pictures when most blocks are unchanged. The debug
log reports admitted input proof bytes, including block offsets.

Every frame must match all three planes before the host retimes and
replays a complete group. Byte comparisons cover unchanged gaps and
the final partial block. The exporter can omit a scan when the immutable
input is the same allocation as two positions ago and both positions
refer to one stored picture. An input retained this way may still need
encoding after a later mismatch. Only the final loop replay count measures
pictures served from encoded samples. Output can lag by one interval.
Rendering, input comparison, audio and writing the samples still cost time.

A first group larger than its requested bitrate times its duration is
ineligible for replay. On a budget miss, changed picture or incomplete
last group, one new pinned process encodes from the beginning of that
group to the end of the movie. It receives any already matched prefix
again. The host swaps each patch into the base for that submission and
restores it afterwards without another full-frame scratch allocation.
No further groups are replayed. A failed restart or excess buffered
output during a prefix rebuild ends the export. The requested bitrate
stays the same, but restarting rate control can change the bytes, file
size and quality even when there are no hits. Check the host log for
the number of pictures replayed. The trial alone cannot predict it.

## Installed CLI input and drain

The trial and movie each use at most two tight I420 slots in the
host-to-writer path. At 3840×2160 that covers 24,883,200 sample bytes
across both slots, excluding other renderer storage, the encoder and
compressed packets.

For ordinary libaom and Kvazaar movies the exporter can lend an immutable packed
8-bit picture to a slot. The writer reads its three planes in place.
The render log counts shared submissions within planar submissions.
The same bytes still cross the pipe. The host uses private buffers for
trials, replay, unshared inputs, conversions and pictures whose spare capacity would exceed the slot budget. No GPU
mapping is lent. A writer credit returns only after all three planes
have been written. An outstanding picture still counts against the
packet window until the parser accepts its output.

For AV1 the trial reads key status directly from each compressed
packet. The live MP4 path reuses its allocation after validating a
single shown picture. A leading empty temporal delimiter still costs
an in-place shift. Check byte identity against the old path, including
colour metadata and key timestamps. Compare sustained moving and
footage UHD exports with short and heavily rendered controls. Record
shared submissions, peak memory, process stalls and cold wall time
together. This optimization is unmeasured.

The receipt counts shared inputs and their logical bytes. A shared
3840×2160 picture sent to Kvazaar avoids a 12,441,600-byte staging copy.
A replay hit can also count as shared and already avoided that upload.
Keep the two counters separate. Held IDRs can retain immutable owners
for up to two input states within the [hold budget](software-bd.md#fixed-qp-held-titles-and-cards). A screen loop stores weak identities per seed
position and keeps the bounded reconstruction for any changed prefix.
Identity can prove equality for a live allocation. Different owners
still require exact plane comparison. A change to the last chroma
sample must invalidate the match.

Compare whole exports on the same pinned build with identical decoded
pictures, video bytes, timing and key positions. Include unique frames,
alternating holds and dense motion. Check peak memory and time spent
waiting for credits alongside wall time. Heavy matte, blur, adjustment
or expression work can dominate any savings here. This optimization
does not remove rendering or the child process transfer. Unmeasured.

The child must exit successfully after its output closes. When the first
exit check finds it still running, the next check starts after a 100 µs
sleep. Successive waits double up to 25 ms. A short movie pays for this
race twice if both the trial and the live process close their pipes just
before exit. Measure both waits separately. If both processes have
already exited at EOF, this change saves no time. Verify identical input
samples, output, cancellation and failed-drain handling before comparing
cold export times.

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
