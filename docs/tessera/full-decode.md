# Isolated movie decode

Hypothesis (unmeasured). On Linux, an explicitly supplied hardware decoder can amortize device startup over several adjacent frames. Downloading NV12 or P010 directly into the media reader's ordinary packed Y, U and V planes avoids a separate RGB round trip. Device download, process pipes and chroma separation still cost copies.

Counterexample. A reordered or edited movie can produce the expected byte count while assigning the wrong frame at a seek. A helper can also exit unsuccessfully after writing the requested picture. Use the existing index, start a new independent fragment at an IDR, check every returned timestamp and frame, drain to EOF and require successful exit before publishing anything. Keep the software cursor independent.

Limits. Admit only bounded, progressive, constant-rate MP4 video with one unambiguous sample description, explicit limited BT.709 colour and matching 4:2:0 depth. Refuse ambiguous timing, unsupported layouts, draft work and unconfigured systems. An operator must supply and trust the executable and drivers. Process isolation is not an OS sandbox. No binaries are bundled or run for this change.

Later kill test. Compare every Y, U and V code, presentation time, aspect, colour and seek result with fresh software reads for sequential, alternating, backwards and final-frame requests. Inject a missing device, wrong depth, altered time base, short/extra output, late nonzero exit, cancellation and stalled pipes. Reject stale output, surviving workers, suppressed software errors or unbounded memory. Measure wall time, host plus child RSS and device memory separately before making a performance claim.

## Operator contract

Set `EFFECTCRAFT_HW_DECODE=vaapi` and `EFFECTCRAFT_HW_RENDER_NODE=/dev/dri/renderD128` (choose the actual node), or `EFFECTCRAFT_HW_DECODE=cuda` (device 0). Both require `EFFECTCRAFT_HW_FFMPEG` pointing to an absolute, trusted, executable native Linux file named `ffmpeg`. Keep the executable, dependencies and installation directories protected from modification. The process uses an open descriptor, an empty environment apart from the C locale, a fixed command and three private pipes. No source path, project argument, inherited loader settings or audio track goes to the decoder. No other OS is enabled here.

The reader accepts avc1 Baseline, Main or High at 8 bits and hvc1 Main at 8 bits or Main10 at 10 bits. It requires a single parameter-set chain, four-byte NAL lengths, one slice per picture, IDR start, no in-band updates or SEI, square pixels, identity orientation, no edits, no reordered samples, constant positive duration and zero time origin. Unsupported sources use the existing reader. Internal fragments use one ordinal per frame at a fixed clock. Matching framecrc time base, ordinal, duration, size, aspect and checksum bind that ordinal to raw output. The source index supplies the actual ticks. A hardware surface is required by the download filter with automatic conversion disabled. This is a backend request, not independent evidence of a particular physical device or driver.

One process at a time, at most 120 samples, 16 MiB of compressed samples, 384 MiB of total raw pipe output, 64 KiB of receipts and a 12-second process deadline. Each picture is even and at most 4096 × 2160. Keep up to 16 requested and following pictures within 64 MiB and the remaining ordinary GOP cache allowance. The first uncached request outside a batch starts again from its own sync sample. A busy device, over-budget seek or unsupported packet goes to software. A failed process disables the route for the opened source. Cancellation discards the batch. The process limit and single-allocation cap do not bound total driver or child RSS. Use OS resource controls for that. The executable must not fork descendants.

The media cache holds tightly packed CPU YUV planes. There is no external GPU surface import or device-resident handoff. Hardware output, speed and parity are unmeasured. A hardware decoder may conceal corrupt slices differently despite strict error handling. This path is opt-in. Pictures made from it
stay in memory for the session and are never written to the disk caches, whose keys do not name
the decoder.

Regression inputs are original inline NV12, P010 and length-prefixed header examples plus the existing in-memory H.264 movie generator in the media crate. No third-party samples or executables were added. Cases authored, no checks or builds run.
