# Measuring clone-and-patch delivery

Run `python3 bench/cow_linker.py previous.mp4 revision.mp4` on immutable
movies. Use `--folder` to select a scratch destination. For native cloning
choose the same filesystem as the previous file. The probe creates and
verifies a private delivery, then removes it. It never replaces a user file.
The existing exporter has its own recovery journal and publication checks.
This experiment does not change them.

The revision stands in for the muxer's complete output stream. The probe
tries Linux FICLONE on x86-64 or arm64, or macOS clonefile. It compares
the clone with the revision in 1 MiB windows, writes adjacent dirty 4 KiB
blocks together, and truncates stale tails. All bytes count, including
movie headers, audio and indexes. If cloning fails it copies the entire
revision to a fresh file and measures potential reuse separately.

Read each JSON receipt as follows.

- `method` names the actual operation. For `copy`, inspect `clone_errno`.
- `written` counts bytes issued by the writer. `task_write_bytes` is the
  Linux process write accounting delta when available. Allocation rounding
  and deferred IO can affect it. Neither proves physical space savings.
- `delivery_ns` includes clone attempt and patch or fallback through close.
  It excludes verification, diagnostic scans, fsync, publication, encoding
  and muxing. It cannot establish the share of iterative wall time.
- `reusable / size` measures equal bytes at the same offset in equal blocks.
  Aggregate by summing bytes across edits. Keep unchanged controls separate.
  `dirty` includes growth. `runs` counts writes split at window boundaries.
- `shifted` counts additional dirty full blocks matching at the file length
  displacement `delta`. These bytes are **not** saved. For example, a
  one-byte insertion can leave a long shifted suffix. Filesystems often
  require aligned range clones. Multiple changes can hide other matches.

For an adversarial corpus, encode a disabled overlay control and enable the
same overlay for three frames at early, middle and late positions. Hold
pixel format, GOPs, quantizer, frame count and mux settings fixed. Check
format with ffprobe. Test unsupported volumes separately. Run the unit
tests with `python3 -B -m unittest discover -s bench -p test_cow_linker.py`.

References include the [Linux FICLONE manual](https://man7.org/linux/man-pages/man2/ioctl_ficlone.2.html)
and Apple's [APFS cloning APIs](https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/APFS_Guide/ToolsandAPIs/ToolsandAPIs.html).
