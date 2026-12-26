# Reading a large continuous MP4 history

Native library experiment for explicit spill-enabled jobs. The queue and CLI retain their usual policy. The reader needs one complete entry made by a compatible producer. It cannot reconstruct a long history from independent groups. Small entries keep the one-pass path.

For sealed entries above 64 MiB, one open handle supplies both passes. The first pass validates the complete envelope, embedded key, timestamps as stored, packet count, initial sync, lengths, checksum and source dependencies. It records the exact 13-byte header and a payload checksum for each sample. The second pass seeks to the first record, compares each header, fills one reusable packet buffer and compares its checksum before muxing. This detects accidental changes. Cache checksums provide no authenticity against hostile files. No verification pass establishes decoder conformance.

The first pass is cancellable in chunks. An invalid candidate before selection is a miss. Once replay begins, a read or validation failure aborts the staged movie. The muxer never switches to a fresh suffix. Completion requires consuming the expected number of packets, matching the footer and file length, and rechecking source stamps and dropped paths. The host rechecks those dependencies before publication. The existing source model cannot prevent concurrent edits after validation.

Limits are 1 GiB sealed, 65,536 samples, 1 MiB of serialized dependencies and 64 MiB per packet. A source list can take more space decoded. The index uses one small record per sample. The first pass uses a 64 KiB scan buffer. Heap costs for muxing, encoder setup, audio, dropped paths and concurrent exports are additional.

For ten minutes at a hypothetical 10 Mb/s, the packet data alone is approximately 750 MB. Two passes plus a new output move about 2.25 GB before audio and metadata. The target is bounded memory for otherwise ineligible unchanged or audio-only exports. Slow storage can erase the advantage. No throughput or peak-memory result is available.

Reject on stale reuse after a source mutation, truncated or replaced content reaching the muxer, mixed rate histories, publication after failure, or a packet timeline or audio edit that differs from the continuous baseline. Compare cold, unchanged, picture-edited, audio-only and post-eviction cases separately. Include valid and corrupt histories straddling all size and count limits.
