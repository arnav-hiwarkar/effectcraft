# Mapped GPU input for hardware export

**Status** — opt-in source experiment, unbuilt and unmeasured. At the
starting revision b3ea0f47c, a native GPU already supported directly
mappable packed buffers. The v1 helper already accepted NV12 and P010LE
from the CPU. The GPU path still materialized three vectors and used
planar transport. This experiment connects those paths.

## Admission and ownership

Use a native CLI render with `--gpu` and an explicit trusted
`--video-helper`. Use a GPU-enabled project and confirm which renderer
actually ran. Set `EFFECTCRAFT_GPU_SURFACE_LEASE=1` for the export.
Devices without MAPPABLE_PRIMARY_BUFFERS copy tight packed storage into
a readback buffer and lend that mapping to the helper. To request direct
storage mapping on a supported headless device, also set
`EFFECTCRAFT_GPU_DIRECT_MAP=1` before device creation. Compare both
routes on discrete GPUs. [wgpu's feature guide](https://docs.rs/wgpu/latest/wgpu/struct.Features.html#associatedconstant.MAPPABLE_PRIMARY_BUFFERS)
warns that mapping primary buffers can be expensive on separate memory.
The standalone host example alone does not attach a GPU.

The job must report hardware use and accept the exact semiplanar layout.
Keep the existing progressive RGB, limited BT.709, full-size, uncropped
and unscaled admission. Skip persistent read logging and CPU adapters.
NV12 requires width divisible by four. P010LE requires even width, a
deep project, direct float conversion and valid high-aligned limited codes.
Both require even height. Preserve 8-bit RGB dithering for deep projects
delivering NV12. An 8-bit project delivering Main10 keeps the planar
RGB8 conversion. A missing capability or busy surface credit can still
use the ordinary packed GPU route. A bad map or invalid completed input
takes the existing render retry before submission. A failed hardware
submission aborts the movie.

The packing shader writes tight Y followed by CbCr. Each invocation owns
complete output words. The queue pins submitted work separately from the
reader. Successful mapping precedes publication. A held picture can
outlive its batch or serve several timestamps. Final release drops the
view, unmaps once and only then returns the buffers to the matching pool
generation. Cancellation discards pending buffers. A trim invalidates
recycling without revoking an already completed picture. The common
256 MiB pool admits at most two such slots, each charged at most 64 MiB
including parameters and any staging allocation. Two staged UHD P010
pictures each need 49,766,400 bytes plus parameters. Keep room for
planar input under backpressure.
The opt-in queue caps lookahead at two. Record any lost overlap.

The v1 host borrows the map for a synchronous exchange-file write. The
helper reads its own slot and may retain its encoder input independently.
This is zero owned host-plane copies on the producer for admitted frames.
There is **no cross-process GPU handle import**. No device handle, mapping
address or queue index travels over JSON. File slot reuse cannot signal
native surface release. An actual import would require an exportable
allocation, matching device and generation, compatible plane pitches,
authenticated handle transport, producer completion and explicit encoder
release before reuse. No such contract exists in v1.

## Planar encoder inputs

A native hardware GPU can fuse the final translated Normal layer
when producing separate Y, U and V planes for a software encoder or
when the hardware surface queue is full. This path requires no helper
or surface lease. It preserves the existing low-aligned ten-bit words
and the reader's removal of row padding. The semiplanar variant instead
interleaves U and V and uses the high ten bits for P010. Both layouts
can occupy the same number of bytes, so a reused allocation alone
cannot identify the packing.

Odd planar frames use the one, two or four pixels present in each
chroma cell. Mean-colour chroma keeps the original planar conversion.
Odd hardware output is refused before shader creation. An odd input may
still resize to a supported even output. Software GPU adapters keep the
ordinary renderer. Both layouts admit integer translations and bilinear
pans. Bilinear filtering keeps all four taps, including neighbours
with zero weight that can still produce NaNs. For small source buffers
(up to 4096 pixels) with a verified safe channel range, aligned axes
skip the second tap. Exterior taps are transparent.
Bicubic sampling, fractional nearest-neighbour placement, scaling,
rotation, multiple shutter samples and an unavailable fused pipeline
use the prepared layer in the original warp.

## Byte movies and coverage

The same final draw can feed the existing byte movie converter on
native hardware GPUs. Uncompressed and ProRes byte inputs keep the
selected background, straight RGBA, premultiplied RGBA or matte mode.
VP9 alpha keeps a separate full-resolution coverage plane. Its chroma
mean repeats the last column or row at odd edges. Luma and coverage
are written once per real pixel. Colour can be dithered and coverage
keeps its original undithered rounding.

This route requires the exporter's existing progressive, uncropped,
unscaled byte input admission. Deep encoder inputs retain their existing
paths. A missing fused pipeline reuses the prepared layer in the normal
warp before byte conversion. NV12 and P010 carry no alpha plane.

## Byte ledger

For one fresh aligned picture, count reads and writes separately. Let A
be 1.5 B/px for NV12 or 3 B/px for P010LE. At UHD those are 12,441,600
and 24,883,200 bytes. Each full copy costs 2A. Map span, lifetime and
held capacity add no copy by themselves.

| Logical stage | Staged planar | Direct planar | Staged lease | Direct lease |
|---|---:|---:|---:|---:|
| RGBA32F texture read | 16 | 16 | 16 | 16 |
| Packed storage write | A | A | A | A |
| Explicit staging | 2A | 0 | 2A | 0 |
| Owned host plane copy | 2A | 2A | 0 | 0 |
| Producer subtotal, 8-bit / 10-bit | 23.5 / 31 | 20.5 / 25 | 20.5 / 25 | 17.5 / 19 |
| Host to file | 2A | 2A | 2A | 2A |
| File to VT input or scratch | 2A | 2A | 2A | 2A |
| VT planar scratch to CoreVideo | 2A | 2A | 0 | 0 |
| Through VT input, 8-bit / 10-bit | 32.5 / 49 | 29.5 / 43 | 26.5 / 37 | 23.5 / 31 |

For the final translated Normal draw, compare the whole sequence
from the backdrop onward. Fusing this draw into either packing kernel removes
the full float canvas write and subsequent read, 32 logical bytes per
pixel. A sole visible layer also saves the 16-byte transparent backdrop
read. The blank texture can still be allocated and bound. Multilayer
draws retain the backdrop read. The table starts at an already rendered
canvas and excludes these savings.

These are logical payload passes for the bundled VT helper. Exclude
allocation zeroing, validation scans, control traffic, padding, driver
copies, cache effects and encoder reads. P010 has range or alignment
checks in export, host and helper. Other helpers may repack. Map access
can be slow on discrete devices. The modeled savings against direct
planar are **6 or 12 B/px** through VT input, assuming one lease per
display frame. For N repeats charge the producer once and delivery N
times. CPU fallback must be accounted separately.

The historical 41 B/px estimate starts at footage decode and uses a
different pipeline. Its 12–16 B/px target assumes a byte canvas and a
fused sink. Here the final float texture read alone consumes 16 B/px.
Even perfect native import with one encoder read still costs 16 + 2A
at this boundary. Reaching 14 for plain opaque 8-bit footage requires
a different producer, for example decode write 1.5, warp read and byte
canvas write 5.5, canvas read and final plane write 5.5, encoder read
1.5. This branch cannot establish that budget or a cold 10× gain.

## Prove it wrong

Compare planar output and leases with and without staging on the same host
and adapter. Alternate order for at least five cold pairs per scene.
Keep depth, encoder, GOP, rate, quality, audio, concurrency and delivery
settings fixed. Include startup, drain, validation and publication.
Run diagnostics separately with
`RUST_LOG=effectcraft_gpu=debug,effectcraft_helper_host=debug`.
Use a fresh process or subtract cumulative counters on an isolated
context. The GPU record gives submitted pixels, mapped span, explicit
copy bytes, allocation and copy time excluding map waits, and completed
lease bytes. The hardware receipt counts accepted submissions, including
holds. The helper-host record times successful input writes excluding
slot waits and control sends. These intervals can overlap. Never add
them to infer exposed wall time. A zero mapping count proves no trial.

| Regime | Expected limitation or disproof |
|---|---|
| Demo and heavy effects | Draw or intermediate downloads may dominate. Count every fallback. |
| Static titles and cards | Holds amortize producer work. Every display sample still needs delivery. |
| Moving artwork and footage | Fresh frames expose the most producer copies. Decode uploads can dominate. |
| 4K | More bytes saved per frame. Compare discrete and shared memory separately. |
| Deep 10-bit | Check sub-byte ramps, CbCr order and all alignment bits. Include validation cost. |
| Alpha, odd dimensions, crop, resize and fields | Preserve existing refusal or fallback. No credit for silently changed output. |

Reject changed dimensions, colour, depth, PTS, keyframe or audio alignment
on independent decode. Exercise delayed replies, cancel, loss, trim,
held frames and asymmetric chroma. Report per-scene wall, memory, actual
route counts, geometric mean and worst regression. Compare otherwise
identical runs with and without removable copies. Park a regime when
exposed copies are below 8% of frame wall. Even perfect removal then
gives less than 1/0.92 or 1.087×. A 10× win from copies alone would
require 90% of wall to disappear. Separate scheduling changes from copy
cost before attributing the difference.

The archived SwiftShader proxy measured 0.65 ms for a UHD mapped I420
copy versus 386.41 ms for the shader, with direct NV12 slower overall.
Park that software regime. Historical fork capture 71753ae34 used a CPU
compositor and a null helper. Its two-slot UHD transport cost 3.94 ms
per frame versus 0.51 ms for a plain copy. Neither experiment measures
a physical GPU with a real encoder. The hardware kill verdict is open.
