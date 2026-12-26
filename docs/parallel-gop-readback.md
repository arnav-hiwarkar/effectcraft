# Packed GPU readback for parallel groups of pictures

This opt-in experiment targets first exports of RGB video where the GPU renders frames and software encoders process several independent groups of pictures (GOPs) in parallel. It changes the handoff from the GPU to the encoder. It has no measured timing, memory or quality result.

## Scope

Set `EFFECTCRAFT_GPU_GOP_PLANES=1` for the export process. A headless render also needs `--gpu` and a GPU-enabled project. For a controlled comparison, set `EFFECTCRAFT_RQ_RENDERER=gpu` on both sides, run without an encoded disk cache and vary only the experiment switch. An unset switch retains the ordinary export path.

The renderer must already be chosen when this output begins. A job that starts by measuring CPU and GPU performance keeps its original path throughout. With a persistent export cache configured, the experiment stays off even on a cold miss. Existing cache identities do not distinguish CPU and GPU rounding. There is no migration or removal of existing cache entries.

Use a non-footage animation with multiple keyframe intervals and enough memory and CPU workers for parallel groups. Candidate formats are constant-quality HEVC or AV1 in MP4, AV1 in WebM, and opaque VP9 in WebM without a bitrate target. The scheduler still limits parallelism. With four workers and 1920×1080 RGB pictures the encoder working-set estimate permits up to four lanes. At 3840×2160 it permits only one. H.264, bitrate-controlled video, serial groups, deferred GPU readbacks and comps that draw movies keep their current routes.

## Why this may help

The parallel scheduler requests indices a keyframe interval apart. Previously it obtained floating-point images and prepared the encoder input on the CPU. The experiment asks for the same indices in the same order using the existing GPU 4:2:0 conversion. Each request finishes inside its existing render slot. There is no extra pair of pending buffers, retained previous picture or change to the packet watermark.

Theoretical final readback per 1920×1080 picture, excluding effects, intermediate transfers and device-specific overhead.

| Representation | Bytes |
|---|---:|
| Four 32-bit floating-point channels | 33,177,600 |
| Packed 8-bit 4:2:0 | 3,110,400 |
| Packed 10-bit 4:2:0 in 16-bit words | 6,220,800 |

The smaller transfer can also avoid producing and converting a full CPU RGBA image. Codec work, mapped-plane copies and output writes remain. Transfer ratios cannot predict whole-export time or peak memory.

## Correctness boundaries

Only RGB pictures eligible for the existing progressive, exact-size GPU path can use it. Cropping, resizing, coded-size mismatch, fields and alpha use the existing fallback. VP9 keeps its own chroma averaging. An 8-bit project targeting Main10 can use 10-bit planes derived from 8-bit values. True deep Main10 bypasses the experiment. A failed or malformed readback falls back at the same output index and the fallback owns frame completion. A device loss can change the compositor during an export.

GPU arithmetic can differ from CPU conversion. Before accepting any result, establish the actual lane count, adapter and packed readback count. Separate declined or lost-device cases. Test nonadjacent samples, mixed fallback, odd sizes, channel and depth changes, cancellation, the final short group, the packet watermark and replay exclusion. Compare decoded pictures, color metadata, timestamps, duration and audio. Measure paired whole exports through final writes with peak memory on real devices and report each scene, the geometric mean and the worst regression. Reject any invalid output or loss of ordering, frame completion, admission limits or cache isolation.
