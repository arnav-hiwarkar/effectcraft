# Isolated movie decode

Hypothesis (unmeasured). On Linux or macOS, an explicitly supplied hardware decoder can amortize device startup over several adjacent frames. Downloading NV12 or P010 directly into the media reader's ordinary packed Y, U and V planes avoids a separate RGB round trip. Device download, process pipes and chroma separation still cost copies.

Counterexample. A reordered or edited movie can produce the expected byte count while assigning the wrong frame at a seek. A helper can also exit unsuccessfully after writing the requested picture. Use the existing index, start a new independent fragment at an IDR, check every returned timestamp and frame, drain to EOF and require successful exit before publishing anything. Keep the software cursor independent.

Limits. Admit only bounded, progressive, constant-rate MP4 video with one unambiguous sample description, explicit limited BT.709 colour and matching 4:2:0 depth. Refuse ambiguous timing, unsupported layouts, draft work and unconfigured systems. An operator must supply and trust the executable and drivers. Process isolation is not an OS sandbox. No binaries are bundled or run for this change.

Later kill test. Compare every Y, U and V code, presentation time, aspect, colour and seek result with fresh software reads for sequential, alternating, backwards and final-frame requests. Inject a missing device, wrong depth, altered time base, short/extra output, late nonzero exit, cancellation and stalled pipes. Reject stale output, surviving workers, suppressed software errors or unbounded memory. Measure wall time, host plus child RSS and device memory separately before making a performance claim.

## Operator contract

On Linux set `EFFECTCRAFT_HW_DECODE=vaapi` and `EFFECTCRAFT_HW_RENDER_NODE=/dev/dri/renderD128` (choose the actual node), or `EFFECTCRAFT_HW_DECODE=cuda` (device 0). Both require `EFFECTCRAFT_HW_FFMPEG` pointing to an absolute, trusted, executable native Linux file named `ffmpeg`. Keep the executable, dependencies and installation directories protected from modification. The process uses an open descriptor, an empty environment apart from the C locale, a fixed command and three private pipes. No source path, project argument, inherited loader settings or audio track goes to the decoder.

On macOS set `EFFECTCRAFT_HW_DECODE=videotoolbox` and point `EFFECTCRAFT_HW_FFMPEG` directly at a trusted, absolute, regular Mach-O or universal executable named `ffmpeg`. Resolve installation symlinks first. Set-ID and group- or world-writable binaries are refused. macOS launches by path. Rechecking the file identity against an open descriptor before each launch detects replacements between batches but cannot prevent a race during launch or in-place changes. Protect the whole installation. The environment, fixed arguments and pipe isolation follow the Linux policy. These process settings affect full-resolution movie reads throughout the application. Leave them unset for software. The encoder helper is configured independently.

The reader accepts avc1 Baseline, Main or High at 8 bits and hvc1 Main at 8 bits or Main10 at 10 bits. It requires a single parameter-set chain, four-byte NAL lengths, one slice per picture, IDR start, no in-band updates or SEI, square pixels, identity orientation, no edits, no reordered samples, constant positive duration and zero time origin. Unsupported sources use the existing reader. Internal fragments use one ordinal per frame at a fixed clock. Matching framecrc time base, ordinal, duration, size, aspect and checksum bind that ordinal to raw output. The source index supplies the actual ticks. A hardware surface is required by the download filter with automatic conversion disabled. This is a backend request, not independent evidence of a particular physical device or driver.

One process at a time, at most 120 samples, 16 MiB of compressed samples, 384 MiB of total raw pipe output, 64 KiB of receipts and a 12-second process deadline. Each picture is even and at most 4096 × 2160. The initial window holds up to 16 requested and following pictures within 64 MiB and the remaining ordinary GOP cache allowance. The first uncached request outside a batch starts again from its own sync sample. A busy device, over-budget seek or unsupported packet goes to software. A failed process disables the route for the opened source. Cancellation discards the batch. The process limit and single-allocation cap do not bound total driver or child RSS. Use OS resource controls for that. The executable must not fork descendants.

The media cache holds tightly packed CPU YUV planes. There is no external GPU surface import or device-resident handoff. Hardware output, speed and parity are unmeasured. A hardware decoder may conceal corrupt slices differently despite strict error handling. This path is opt-in. Pictures made from it
stay in memory for the session and are never written to the disk caches, whose keys do not name
the decoder.

Regression inputs are original inline NV12, P010 and length-prefixed header examples plus the existing in-memory H.264 movie generator in the media crate. No third-party samples or executables were added. Cases authored, no checks or builds run.

## Mac surface residency experiment

The reader requests [VideoToolbox hardware frames](https://mediacoding.dev/library/the-complete-guide-to-hardware-acceleration-in-ffmpeg) with `-hwaccel videotoolbox -hwaccel_output_format videotoolbox_vld`. One private fragment can contain several closed IDRs. Every sync flag must still agree with the access unit. The [trim filter](https://ffmpeg.org/ffmpeg-filters.html#trim) counts pictures before `hwdownload`. For a request at ordinal 59 within the fragment, the first 59 frames establish decoder references without crossing the raw pipe. The first returned receipt must still say 59. The host checks every downloaded picture and the final exit status. Linux keeps its existing full-preroll verification.

Residency ends at the download filter. NV12 luma goes straight to its final plane. One reusable 64 KiB block stages interleaved chroma and P010 words as the host checksums and unpacks them. No Core Video handle leaves the process. A cache hit needs no child. When every picture of a multi-picture window was requested and the next request immediately follows it, the Mac reader can grow to 64 pictures or 256 MiB, subject to the same source cache, sample and input limits. Other misses start small again. Each miss that starts a process pays startup and decodes again from an IDR.

Debug logs give input frame count, preroll removed before download, verified raw bytes, cached frames and elapsed microseconds from process setup through verification and cache insertion. Clearing a window logs its distinct frame use. These counters omit failed batches and fragment preparation. Use whole-export wall for the decision. A successful receipt alone cannot prove physical acceleration or pixel parity.

### Decision on real hardware, still pending

Compare fresh software and opt-in runs on the same Mac, alternating order with identical source, export settings, cache state, concurrency and encoder. Include startup, fallbacks and final drain. Use several paired runs per cell. Report the ratio of summed per-cell median cold software times to summed candidate times, each cell's ratio, and the eligible fraction. Include fallback jobs in the overall number. Report warm runs separately.

| Axis | Required contrasts |
| --- | --- |
| Footage | AVC Baseline, Main and High, HEVC Main and Main10, 720p through UHD, 24 through 60 fps including fractional rates, short and long GOPs, all-IDR and short tails |
| Pictures | Flat fills, moving type, fine texture, noise, fast motion and cuts, near-black gradients and saturated chroma |
| Access | Forward, repeated holds, strides, reverse, final sample, cuts across sync points, two time offsets on one movie, multiple sources contending for the process |
| Export | Decode-heavy full-size opaque movie, scaled draft, masks, grading, blur and multiple layers, CPU and hardware encoders held fixed within each pair |
| Refusals | Edits, B frames, VFR, SEI, rotation, non-square pixels, full range, HDR, unsupported chroma, malformed samples, exhausted cache and missing device |

Compare every code, PTS, colour tag, aspect and ordered rendered frame with software. Exercise cancellation during each pipe, truncated and extra output, timestamps rebased to zero, bad P010 padding, late process failure and executable replacement. Track process count, bytes per requested frame, host and child RSS, device memory and cache use. Verify that no hardware-derived frame is persisted to disk.

**Kill below 1.10× or when copies consume the decode saving.** Use a matched device trace ending before download to estimate the exposed cost of download, IPC, verification and unpack. Subtract only non-overlapped wall time. At UHD a retained frame alone is 12,441,600 NV12 or 24,883,200 P010 wire bytes. At 60 unique frames/s that is about 0.75 or 1.49 GB/s before extra copies and unused prefetch. If less than 1/11 of baseline wall is removable, even free decode misses the threshold. Reject any parity, fallback or resource failure regardless of time. These are byte counts and rejection criteria, with no Mac measurement yet.
