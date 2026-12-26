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
them through completion and join the worker on all exits. Serialize writes, seeks
and flushes, retain the first error and require successful drain and data sync before
publication. Fall back before accepting bytes if the pool or worker cannot start.
Keep the muxer's layout. This layer cannot bound a front-loaded `moov`, rewrite
chunk offsets or safely recover from an oversized header. It must never guess a
reservation and patch over payload.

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
patch. Replacement journals, compressed formats and memory sinks stay dense.
The file's reported length includes all holes. Space savings depend on the
filesystem. Check allocated blocks separately from producer bytes, queue
traffic and wall time. Dither and hidden RGB can make transparent pixels
ineligible. Alternating gaps and data can increase the system call count.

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
