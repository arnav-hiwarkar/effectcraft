# Packed GPU readback for parallel groups of pictures

Eligible parallel groups of pictures (GOPs) request packed GPU output by default. Each request stays inside its existing render slot. The default has no measured timing, memory or quality result.

## Scope

Set `EFFECTCRAFT_GPU_GOP_PLANES=0` to disable packed handoff for parallel groups. Unset the variable or use `1` to permit it. Other explicit values disable it. Headless rendering needs an attached GPU and a GPU-enabled project. For a controlled comparison, set `EFFECTCRAFT_RQ_RENDERER=gpu` on both sides, run without an encoded disk cache and vary only the packing switch.

Auto measures the same handoff used for later frames. The GPU probe requests packed output and the CPU probe converts the rendered picture on the host. Only the chosen renderer's probes are retained. A CPU choice leaves the following groups eligible for CPU reuse. A configured persistent export cache excludes packed GOP readback even on a cold miss because the cache identities do not distinguish the two rounding paths. Deferred devices are excluded.

The callers include parallel HEVC and AV1 in MP4 and AV1 and VP9 in WebM. The scheduler still decides whether to open multiple lanes. Serial groups use their existing movie path independently of this switch.

## Why this may help

The parallel scheduler requests indices a keyframe interval apart. Previously it obtained floating-point images and prepared the encoder input on the CPU. The packed route requests the same indices in the same order using the existing GPU movie conversions. Each request finishes inside its existing render slot. There is no extra pair of pending buffers, retained previous picture or change to the packet watermark.

Theoretical final readback per 1920×1080 picture, excluding effects, intermediate transfers and device-specific overhead.

| Representation | Bytes |
|---|---:|
| Four 32-bit floating-point channels | 33,177,600 |
| Packed 8-bit 4:2:0 | 3,110,400 |
| Packed 10-bit 4:2:0 in 16-bit words | 6,220,800 |

The smaller transfer can also avoid producing and converting a full CPU RGBA image. Codec work, mapped-plane copies and output writes remain. Transfer ratios cannot predict whole-export time or peak memory.

## Correctness boundaries

The existing per-frame guards decide whether the requested dimensions, channels, field order and conversion are supported. Progressive RGB pictures can use compatible planar, deep Main10, leased surface or supported resize routes. VP9 uses the mean of four byte colours, repeating the last row and column at odd edges. Eligible VP9 alpha exports request colour and coverage together. A failed or malformed readback falls back at the same output index and the fallback owns frame completion. A device loss can change the compositor during an export.

GPU arithmetic can differ from CPU conversion. Before accepting any result, establish the actual lane count, adapter and packed readback count. Separate declined or lost-device cases. Test nonadjacent samples, mixed fallback, odd sizes, channel and depth changes, cancellation, the final short group, the packet watermark and replay exclusion. Compare decoded pictures, color metadata, timestamps, duration and audio. Measure paired whole exports through final writes with peak memory on real devices and report each scene, the geometric mean and the worst regression. Reject any invalid output or loss of ordering, frame completion, admission limits or cache isolation.
