# Lane 8 · Native movie output

**Unmeasured hypothesis.** Coalescing mux writes into a small pool of reusable blocks and
writing them on one worker may overlap storage latency with encoding. Copies, thread
startup, frequent seeks and the final data sync could cost more than the overlap.

**Source finding.** MP4/MOV and WebM pass through `Cx::create` and `Written::stream`.
The muxer borrows a seekable output. WebM patches the segment size before finishing.
Strict storage already stages new files in the destination folder and publishes with
no replacement. An existing file goes through a version-checked recovery journal to
preserve its inode and permissions. Keep this machinery and its cancellation checks.

**Objection and design.** Queue acceptance cannot establish successful output. With
`EFFECTCRAFT_ASYNC_IO=1`, reserve write credits before allocating fixed blocks, keep
them through completion and join the worker on all exits. Serialize writes, positioning seeks
and flushes, retain the first error and require successful drain and data sync before
publication. Fall back before accepting bytes if the pool or worker cannot start.
Keep the muxer's layout. This layer cannot bound a front-loaded `moov`, rewrite
chunk offsets or safely recover from an oversized header. It must never guess a
reservation and patch over payload.

**Sample offsets.** A position-only query returns the accepted cursor,
including buffered bytes and holes. The worker records its initial file
offset before accepting writes. The synchronous path learns its starting
offset on demand. Moving seeks still drain earlier data, rebase the cursor
and disable sparse writes for header patches. A cached position cannot
clear a recorded failure. Neither position nor queue acceptance signals
durability.

**Limits.** Only native strict streams named with an MP4, MOV or WebM extension
use the worker. It reserves 768 KiB for three 256 KiB blocks per stream.
A debug log records worker start or synchronous fallback. The reported length
comes from file metadata after drain and sync. Stage timings include producer
waits and finalization, without separately measuring concurrent worker time.
Synchronous movie writers also require explicit completion, including fallback
after a failed credit reservation and queue followers. On Unix new movie names
require exclusive rename or an exclusive hard link. Publication fails when
neither is available. Sinks, sequences, private timeline outputs and the default
path stay synchronous. Existing-file publication
still copies in place with rollback. It is neither atomic to concurrent readers nor
crash-atomic during that copy. New names retain exclusive publication. No directory
durability, interruption of a blocked filesystem call or elimination of mux copies
is promised.

**Sparse raw movies on Linux.** While appending to a new private stage, both
writers check full 64 KiB runs for exact zeroes. A gap advances the file
cursor and writes its last byte so even a trailing gap extends the file.
The worker queues a gap after earlier bytes, avoiding an extra payload copy.
A positioning seek permanently disables this path before the first header
patch. Compressed formats, shared journals and memory sinks stay dense.
The file's reported length includes all holes. Space savings depend on the
filesystem. Check allocated blocks separately from producer bytes, queue
traffic and wall time. Dither and hidden RGB can make transparent pixels
ineligible. Alternating gaps and data can increase the system call count.

### Identical retries on Linux

A single strict movie replacement can compare the entire locked destination
against the synced private stage during the version scan. Exact equality
allows publication to leave the destination and its modification time
alone, without writing a second journal image. The original version,
identity, link and stop checks still apply. A mismatch stops the comparison
and restarts the regular backup. A difference near EOF can cost an extra
read of nearly both files. This applies to compressed movies too.

### Replacing a sparse Linux movie

Uncompressed MOV retries use sparse staging by default on Linux. Set
`EFFECTCRAFT_SPARSE_REPLACE=0` to use dense replacement. The movie must own a fresh private journal. This applies to
both synchronous and queued writers. The normal free-space reserve remains
in force even if the filesystem can represent zero ranges as holes.

For changed movies the journal contains the stage followed by a complete logical copy
of the original. The locked backup pass skips zero blocks and explicitly
sets the end of the file to preserve a trailing gap. It also compares each
original block against the staged bytes when the lengths match. After the
backup sync, version and name checks, publication writes coalesced changed
ranges. An identical movie can retain its old modification time. A different
length or more than 4096 separated ranges uses the ordinary full copy.
The destination is synced under lock before the recovery copy is released.
On cancellation or a write error, equal-length patches restore only the
planned ranges from the original image in the journal. A no-op retry needs
no rollback write. Full replacements restore the entire original.
The existing limitations for uncooperative writers, concurrent readers and
power loss still apply.

The target is a reduction in issued writes for sparse alpha and small edits.
There is still a full original scan before staging, another at backup, a
staged read for comparisons and an extra sync. Dense footage and slow reads
can lose. Compare written bytes, allocated blocks, CPU time, sync time and
complete wall time separately. No throughput or latency result is available.

**Reject in later proof** if any movie differs from synchronous mux bytes or reported
length, a partial new name appears, a late arrival is overwritten, a failed drain
changes a prior file, or a failed operation can report success. Inject short writes,
disk full, failed seeks, delayed sync errors, loss of credits, cancellation at queue
saturation, worker failure and destination changes between finish and publication.
Reject a hang after unblocking I/O, leaked credits or live payload capacity beyond
reservations. Compare full-export wall time, finalization time, peak RSS and credit
high-water marks on fast and throttled disks across content types, including small
movies and replacements. Require an end-to-end win on storage-bound jobs and reject
a dense-scene regression above 2%. No builds, tests or measurements in this wave.

## Fragmented video MP4

Set `EFFECTCRAFT_FRAGMENTED_MP4=1` for native queue files with H.264, HEVC or
AV1 video and no audio. The host keeps the ordinary layout for audio jobs,
timeline staging and whole-file sinks. The timing report identifies fragmented
MP4. A file stays private during rendering. A reader that needs early access
must use the library callback.

Set `JobOptions.fragmented_mp4` to `Some(FragmentedMp4 { stream: Some(&receiver) })`
and implement `FragmentStream`. The explicit option rejects audio because the
fragment writer omits AAC preroll groups. It also rejects timeline staging,
non-MP4 outputs and counts outside 1 through u32::MAX. Deadline candidates
cannot use live receivers.

* Accept every byte in order. A callback can end inside a box. The synchronous
  receiver applies backpressure and should impose its own I/O timeout.
* Record cumulative byte length and sample count together at each successful
  checkpoint. Zero samples marks the initialization segment. The first media
  fragment carries one sync picture. Subsequent fragments start at sync samples
  or continue an earlier group when 120 samples or 16 MiB of payload would be
  exceeded. A packet larger than 16 MiB fails the export.
  With certified variable-duration HEVC holds, the checkpoint counts coded
  samples. Use the sum of sample durations to recover elapsed media time.
* Treat all data as provisional, including after `finish`. Only a successful
  export authorizes delivery. A stream error aborts the local stage. The same
  exclusive publication for new files and rollback journal for replacements
  apply as above.
* After a fault, discard the unacknowledged tail. Use a fresh
  `ResumingStream::new(reader, byte_count, sample_count, &receiver)` as the
  stream for the next export. Read the acknowledged prefix from byte zero.
  The adapter compares regenerated bytes and verifies the checkpoint before
  forwarding the suffix. A mismatch requires a fresh delivery. With no
  checkpoint, restart with the original receiver. Store the prefix and its
  checkpoint together if they must survive process loss.

Retry still rebuilds the local file. A strict job with `JobOptions.kept` can
reuse eligible complete packet groups. A retry after the final checkpoint can
avoid sending any more media bytes. Measure prefix read cost, time to first
decoded picture and full export wall time separately. Live software HEVC and
AV1 request one picture for the opening batch once renderer selection is
settled. Parallel encoders can work ahead. This optimization does not change
Auto's calibration sample. All latency and throughput effects are unmeasured.
