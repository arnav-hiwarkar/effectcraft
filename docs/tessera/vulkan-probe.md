# ProRes and FFV1 Vulkan probe

The Linux [host example](../../crates/host/examples/vulkan_probe/main.rs) compares a native encode with a separately installed FFmpeg encoder. It can save a complete verified movie. It runs both paths for measurement and leaves ordinary exports unchanged.

[FFmpeg release notes](https://ffmpeg.org/index.html) place FFV1 compute encoding in 8.0 and ProRes compute encoding in 8.1. An encoder can be missing from a particular build. An implementation can also lack the required input layout, driver support or codec options. AV1 Vulkan uses a separate hardware video path. Its listing is informational only.

## Run the example executable

Use a trusted, immutable installation. Set `EFFECTCRAFT_HW_FFMPEG` to the absolute path of a regular executable ELF file named `ffmpeg` and `EFFECTCRAFT_HW_FFMPEG_SHA256` to its trusted 64-digit hex digest. Symlinks, set-ID and group/world writable files are refused. The child uses the checked descriptor through Linux procfs, a private working directory and a cleared environment with the C locale. The binary pin does not cover the system loader, dynamic libraries or driver. The program is trusted, with no sandbox implied. `EFFECTCRAFT_VULKAN_DEVICE` selects a decimal [Vulkan device index](https://ffmpeg.org/ffmpeg.html#Advanced-Video-options), default 0. Missing configuration exercises native fallback.

```text
vulkan_probe prores 1920 1080
vulkan_probe ffv1 3840 2160
vulkan_probe prores 1920 1080 24 title.yuv title.mov
vulkan_probe ffv1 3840 2160 8 footage.yuv footage.mkv
```

Without input the probe draws one deterministic asymmetric plate with non-neutral chroma and varying low bits. The generator is original to this example. For a clip, supply the exact frame count and tightly packed progressive Y, Cb, Cr planes in that order. Samples use the low ten bits of little-endian 16-bit words, with half-width full-height chroma, limited-range BT.709, 25 fps, no alpha or audio. Raw files have no metadata to verify the caller's colour or plane declaration. Each frame occupies `4 × width × height` bytes. Both dimensions must be even, width 64–4096, height 64–2160. The 256 MiB input cap permits 32 HD or 8 UHD frames. Budget disk space for the input copy, native movie, probe and candidate. The optional final argument must be a fresh filename on a filesystem supporting hard links. Omit it for measurement only.

- First, encode all frames using the native ProRes Standard MOV or FFV1 Matroska writer. Reopen and decode every frame. If the control fails, stop without publishing.
- Inspect exact video encoder names. A listed encoder must pass a one-picture encode at the actual dimensions, followed by the full clip in a fresh process. One-frame input reuses the first result. Each encoder gets 120 seconds. Inventory gets 10 seconds and 1 MiB. The trial checks helper output size against twice the submitted raw size plus 1 MiB. Polling can overshoot that bound while the process runs.
- Require one track, correct dimensions, colour, frame count, keyframes, timestamps and duration. FFV1 requires independent exact reconstruction of every plane with the native [version 3](https://www.rfc-editor.org/rfc/rfc9043.html) decoder. Request range coding, all intra and slice CRCs. Unsupported profiles or experimental-only helpers fall back.
- ProRes requires `apcn`, progressive 10-bit 4:2:2 and no alpha. For each frame and plane, measure mean absolute error against the raw source. Reject either movie above 32 code values in its worst plane and reject a helper result exceeding the native worst by more than two. This catches gross damage. A small spatial defect or subtle temporal error may pass. Compare visual detail, gradients, motion and file size separately.
- On a missing helper, refusal, timeout, incomplete output or decode mismatch, the CPU movie remains available. Only the selected complete movie can be linked to the destination. A successful exit can mean fallback. Inspect `selected`, `helper_stage`, `fallback_reason` and `published` in the JSON.

## Test the speed hypothesis

All regimes below are **unmeasured**. A valid candidate is selected even if slower, so the receipt records the tested implementation. Native receives in-memory planes. The helper reads a staged file and performs [hardware upload](https://ffmpeg.org/ffmpeg-filters.html#hwupload). Automatic format conversion is disabled. Both encode clocks include mux and flush. The helper clock also includes process launch, device initialization, file read, upload, drain and exit. It has about 5 ms polling granularity. Neither clock includes verification or durable storage sync.

Compare `native.encode_mux_seconds` with `candidate.encode_mux_seconds` and inspect the corresponding fps, bytes and errors. Charge `stage_input_seconds` separately for transport. `helper_trial_seconds` includes pinning, inventory, staging, probe, full run and verification. A single-frame probe and candidate share one encode. `experiment_seconds` includes both alternatives. Renderer work, readback, colour conversion into the supplied planes and physical device identification are outside this executable.

| Regime | How to disprove a useful win |
| --- | --- |
| Demo, animated title, cards | Pair flattened inputs by source SHA-256. Charge the original render and compare with any existing hold or intermediate reuse. Inspect sharp edges. |
| Moving graphics, real footage | Use distinct consecutive pictures and noisy chroma. Inspect motion, ordering and rate changes. Require exact FFV1 planes. |
| Heavy effects | Measure renderer contention and readback separately. A faster encoder can still lose on the full export. |
| 1080p and 4K, 10-bit | Run cold and warm trials separately. Count every copied byte and include launch and drain. Short clips cannot establish steady-state throughput. |
| Alpha, odd dimensions, 4:4:4, HDR | Outside the contract. Reject incompatible inputs before staging. Never flatten, pad or relabel them to obtain a positive result. |

Repeat at least five pairs per workload. The probe always runs CPU first, so confirm any lead with a counterbalanced full-export experiment. Require external evidence of physical GPU execution, matched quality and size, and a median paired speedup of at least 10× including delivery before claiming 10×. If encoding accounts for at most 90% of the baseline, even eliminating that work leaves at least 10% of the original time. No fallback qualifies as a GPU result.

## Future GPU-resident handoff

This is a design. The file-based probe always reports `resident=false` and `physical_gpu_confirmed=false`. A Vulkan software driver can pass a live encode.

1. Negotiate a separate capability with a trusted cooperating helper before submission. Match the renderer's Vulkan backend, physical device and driver UUIDs, encoder, profile, dimensions, plane layout, colour, rate and job generation. Query import and export support for the actual tiling, usage, handle types, memory requirements and synchronization primitives. Fall back on any mismatch. An ordinary CLI rawvideo input cannot import a renderer texture.
2. Use dedicated exportable allocations from a bounded slot pool. Convert to 10-bit 4:2:2 on the renderer device with explicit chroma siting and range. Agree on per-plane extents, offsets, row pitches where applicable, padding, bit placement and image layouts. NV12 and P010 both subsample vertically. Neither represents these planes. Count any device-local repack separately.
3. Exchange Linux opaque memory and semaphore FDs over an authenticated local socket using descriptor passing. Track ownership of each duplicated or consumed handle. Keep native Vulkan interop in an audited external boundary. The safe workspace sees a session-scoped lease. [Khronos external synchronization](https://docs.vulkan.org/guide/latest/extensions/external.html) is required in addition to shared memory.
4. Each credit binds a slot and generation to a frame index and timestamp. The producer records writes, layout transition and release to external ownership, then signals readiness. The consumer waits, acquires ownership and reads. It releases and signals completion only after the last GPU read. The producer waits and reacquires before reuse. Reject stale credits and out-of-order completion for another generation. Returning compressed packets alone cannot release a slot.
5. On cancellation, drain or quarantine outstanding leases. On helper death, timeout or device loss, invalidate the session and its unpublished output. Retire resources only when safe. Restart the whole movie through the native path if a replayable source exists, otherwise return an error. Never splice a prefix across encoders. Verify output with the same independent checks and record actual host transfers, GPU copies, stalls, memory pressure and total delivery time.
