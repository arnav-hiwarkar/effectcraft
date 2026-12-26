# Isolated movie decode

Hypothesis (unmeasured). On Linux, an explicitly supplied hardware decoder can amortize device startup over several adjacent frames. Downloading NV12 or P010 directly into the media reader's ordinary packed Y, U and V planes avoids a separate RGB round trip. Device download, process pipes and chroma separation still cost copies.

Counterexample. A reordered or edited movie can produce the expected byte count while assigning the wrong frame at a seek. A helper can also exit unsuccessfully after writing the requested picture. Use the existing index, start a new independent fragment at an IDR, check every returned timestamp and frame, drain to EOF and require successful exit before publishing anything. Keep the software cursor independent.

Limits. Admit only bounded, progressive, constant-rate MP4 video with one unambiguous sample description, explicit limited BT.709 colour and matching 4:2:0 depth. Refuse ambiguous timing, unsupported layouts, draft work and unconfigured systems. An operator must supply and trust the executable and drivers. Process isolation is not an OS sandbox. No binaries are bundled or run for this change.

Later kill test. Compare every Y, U and V code, presentation time, aspect, colour and seek result with fresh software reads for sequential, alternating, backwards and final-frame requests. Inject a missing device, wrong depth, altered time base, short/extra output, late nonzero exit, cancellation and stalled pipes. Reject stale output, surviving workers, suppressed software errors or unbounded memory. Measure wall time, host plus child RSS and device memory separately before making a performance claim.
