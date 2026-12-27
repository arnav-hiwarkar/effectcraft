# Mapped GPU input for hardware export

**Status** — eligible native exports can borrow mapped half-size output automatically. Hardware throughput and
rate-distortion parity remain unmeasured. This route still transfers host
bytes to the helper.

## Admission and ownership

Use a native CLI render with `--gpu` and a trusted `--video-helper`.
Confirm the selected renderer and hardware API in the job report.
Automatic borrowing requires a hardware API session accepting surfaces,
GPU rendering, an exact 2× reduction on both axes, output width divisible
by eight and even height. The device must pass the requested packing probe
at encoder open. Eight-bit projects retain byte-derived P010 conversion.
Set `EFFECTCRAFT_GPU_SURFACE_LEASE=0` to disable borrowing or `1` to
request it outside this geometry, including unscaled output.
Before the first picture in a new mode, a synthetic 24×10 surface or
22×10 planar output must match CPU packing for every active byte.
The planar probe includes the padded end of each chroma row. The probe uses the selected filter,
dither, depth, plane layout and mapping mode. Each GPU pipe remembers
both acceptance and refusal. A refusal preserves the ordinary fallback.
The probe reads only its own generated test surface. It never submits
encoder input. Its transfers appear in device totals and are excluded
from movie frame counts. The probe checks the packing shader, not the
full compositor, individual source frames or encoder quality. The resize
probe exercises a two-to-one reduction. Other filter phases, upscaling,
edge lanes and the fused compositor still need separate comparisons.

Devices without MAPPABLE_PRIMARY_BUFFERS copy tight packed storage into
a readback buffer and borrow it for the exchange write. To request direct
storage mapping on a supported headless device, also set
`EFFECTCRAFT_GPU_DIRECT_MAP=1` before device creation. Compare both
routes on discrete GPUs. [wgpu's feature guide](https://docs.rs/wgpu/latest/wgpu/struct.Features.html#associatedconstant.MAPPABLE_PRIMARY_BUFFERS)
warns that mapping primary buffers can be expensive on separate memory.
Check the staging counters to distinguish these paths.
The standalone host example alone does not attach a GPU.

The job must report hardware use and accept the exact semiplanar layout.
Use progressive RGB, limited BT.709 and no crop. Skip persistent read
logging and CPU adapters.
NV12 requires width divisible by four. P010LE requires even width, a
deep project, direct float conversion and valid high-aligned limited codes.
Both require even height. Preserve 8-bit RGB dithering for deep projects
delivering NV12. An 8-bit project delivering Main10 keeps byte-derived
codes. A missing capability or busy surface credit can still use the
ordinary packed GPU route at unchanged dimensions. A bad map or invalid
completed input takes the existing render retry before submission.
After dispatch, preserve the hardware job’s error and drain policy.

Set `EFFECTCRAFT_GPU_FUSED_RESIZE=0` to disable mapped resize. With both
borrowing and `EFFECTCRAFT_GPU_FUSED_RESIZE=1` requested, other sizes can run in
the packing shader when each reduction is at most 2× and the requested
size matches the visible output exactly. If both leases are pinned or
a lease exceeds its budget, a temporary slot can run the same filter,
copy the tight result and unmap before delivery. If that also fails,
try the separately probed resized planes before CPU filtering. For even
NV12 widths that are not multiples of four, go directly to those planes.
A submitted map that fails validation retries through the ordinary render
and output filter. Never deliver an unscaled
picture at the requested size.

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
The mapped queue caps lookahead at two. Record any lost overlap.

The v1 host borrows the map for a synchronous exchange-file write. The
helper reads its own slot and may retain its encoder input independently.
Leases eliminate the owned producer copy. Temporary pictures pay it.

With negotiated `repeat_surface`, consecutive submissions sharing the same
immutable picture can use `encode.repeat_surface`. The VT host enables this
by default and [also compares owned surfaces](vt-scheduling.md#equal-pictures).
Use `EFFECTCRAFT_RETAIN_SURFACE=0` for the VT full-upload control. Other
providers can opt into identity reuse with `EFFECTCRAFT_RETAIN_SURFACE=1`.
The host keeps only a weak identity. A different
picture, planar input or new job breaks the chain. Each repeat takes its
own display timestamp, output slot and acknowledgement. VideoToolbox
resubmits its retained pixel buffer. The pipe bridge reuses its last
validated bytes but still writes a complete picture to the encoder pipe.
Older helpers keep receiving full pictures.

There is **no cross-process GPU handle import**. No device handle, mapping
address or queue index travels over JSON. File slot reuse cannot signal
native surface release. An actual import would require an exportable
allocation, matching device and generation, compatible plane pitches,
authenticated handle transport, producer completion and explicit encoder
release before reuse. No such contract exists in v1.

## Auto with a small first movie batch

For packed trials with two pictures available, Auto compares the warm-up
in encoder code space. Long jobs with a two-picture window also compare
both timed samples. Each pair is released before the next. The direct
comparison tolerates one code of rounding per component.

A long job with a one-picture window releases the GPU warm-up before
drawing the CPU reference. Two independently keyed fingerprints cover
every packed byte or plane sample. A format change, any detected code
difference or a missing packed result selects the CPU. This probabilistic
screen applies only to the warm-up. It never certifies cached output.
Fingerprinting is outside the throughput comparison and still costs wall
time. A short movie with only one slot uses the CPU reference immediately.
An explicit renderer choice bypasses these Auto trials.

## In-process device completion

`Gpu::submit_device_surface` writes native-size NV12 or P010 to device
storage. Its `consume` method acknowledges queue submission. Use
`consume_fenced` for a result that must wait for the consumer. Poll
`try_finish` until delivery or error. The producer and consumer share
one ordered wgpu queue. A callback retains the input and budget credit
through the last queue read even if the caller abandons its result.
A cache trim, cancellation, timeout or device loss invalidates delivery.

This path has no frame map. It does not export an IOSurface, shared
handle or file descriptor. An external encoder would need its own
import negotiation and a lease held through its encode callback.
The mapped helper path above still transfers host bytes. Device timing
and any gain from native import remain unmeasured.

## Planar encoder inputs

A native hardware GPU can fuse the final affine Normal layer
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
Bicubic sampling, fractional nearest-neighbour placement, perspective
and an unavailable fused pipeline use the prepared layer in the
original warp.

For a native GPU render with progressive RGB and an encoder taking
separate planes, an exact 2× reduction on both axes to an even width and
height is automatic after the packing probe. Set
`EFFECTCRAFT_GPU_PLANAR_RESIZE=0` to disable it or use `1` to try
other supported ratios and odd edges. This is independent
of surface leases and hardware acceleration in the encoder. The first
batch, queued submissions and packed GOP draws use the same admission.
Require the visible and coded sizes to agree, no cropping, no persistent
read tracking and at most 2× reduction per axis. A failed or malformed map
takes the original render and output filter for that picture. The ordinary
unscaled kernel cannot substitute here.

For an even output exactly half the source dimensions, a completed slot
can keep its clean words across edits. The GPU projects source damage
through the bilinear or bicubic footprint before rounding to 64×16
output groups. A patch covering at least half the output uses a full pack.
Staged transfers copy only affected row bands but still map the full frame.
A planar fallback for NV12 must pass the same luma and chroma range checks
as a leased or copied surface.

The filter sees premultiplied pixels before background compositing.
Keep destination-coordinate dither, repeated edges for mean chroma,
byte-derived ten-bit codes for RGB8 and unquantized float input for
deep Main10. The resized planar route can produce odd visible dimensions
for a codec accepting them. Only semiplanar slots use tight CbCr sizing.

## Affine shutters and track mattes

For an unscaled movie conversion, the final plain Normal layer may move
during the shutter. The GPU packer accepts up to 32 placements of one
source. Every placement needs a nonempty clipped footprint. A single unsupported
sample sends the whole placement sequence to the ordinary compositor
with its original divisor. Damage reuse gets the first opportunity.

Translation, rotation, reflection, shear and scaling can share one
bilinear shutter. The affine pipeline takes the same inverse rows and
clipped rectangles as the ordinary warp. It requires a constant unit
homogeneous divisor and no prefilter reduction. Logical foreground traffic
counts four taps per pixel in each clipped rectangle, including transparent
exterior taps. Actual texture reads may be lower.

When consecutive placements have identical sampling records on the GPU,
the shader reuses the preceding colour at that pixel. It retains each
weighted addition in order. For example, 11 samples at one pose followed
by 21 at another require two colour evaluations and 32 additions. A return
to the first pose requires a fresh evaluation. The comparison includes
clipping bounds for affine samples and filter axes for translations.

Inside the union of the sample footprints, each output pixel accumulates
the source in shutter order, including colour at zero alpha. The renderer
places a track matte once using its usual transform and opacity. The
packer applies alpha or luminance, including inversion, then Preserve
Transparency, layer opacity, blending and project quantization. The
matte texture remains live through dispatch. The simple one-sample
pipeline is cached independently of the shutter loop.

With 16 distinct visible samples the ordinary full-canvas accumulator reads and
writes 512 logical bytes per canvas pixel. The fused path keeps that
sum local. This estimate excludes source taps, matte placement, the
final blend and packing. Cropped accumulation changes the comparison.
Measure cold shader startup and sustained export separately, including
encoder drain. No throughput or memory-bandwidth result is implied.

### Repeated work to test

The historical SwiftShader and null-helper measurements below cannot
establish a hardware win. Test whether holding the sampled colour in a
register also pays before packing, on ordinary dense and rectangular
shutters. The 11 + 21 example at 3840 × 2160 would take accumulator
reads and writes from 8,493,465,600 to 530,841,600 logical bytes. A
continuous pan with 32 different placements saves none. A stationary
layer already reduced to one placement saves none either.

The ordinary walk groups adjacent active samples with identical warp
parameters and mip depth. It leaves sparse tile routing unchanged. The
packer uses native bytes for multiple poses when their clipped foreground
taps total at most four per source pixel on average. This is a heuristic.
Repeated edges count, consecutive equal poses share taps, and a larger
total pays for one expansion. A previously expanded picture in the same
encoder wins first. Only a queue upload can be reused by the next encoder.
The last shared decoded picture occupies spare picture cache budget until
replacement or trim. Each draw still asks the media source for its frame.

For a decoded 8 bpc picture, test native taps on short or clipped shutters
and reuse of the same immutable upload across packed draws. A UHD upload
is 33,177,600 bytes. Expanding it once reads and writes another 165,888,000
logical bytes. Keep upload counters separate from packer taps, charging
four bytes per native tap and sixteen per float backdrop or matte tap.
Compare changed pictures, dense motion, mips, odd repeated edges and
out-of-order submissions. Reject a changed output, stale frame, extra
copy or sustained slowdown through encoder drain.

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
| File to VT input | 2A | 2A | 2A | 2A |
| VT planar row scratch and interleave | 4A/3 | 4A/3 | 0 | 0 |
| VT planar luma shift, 10-bit only | 4A/3 | 4A/3 | 0 | 0 |
| Through VT input, 8-bit / 10-bit | 31.5 / 51 | 28.5 / 45 | 26.5 / 37 | 23.5 / 31 |

At integration revision 603256018 the VT reader places Y and the two
halves of each chroma row directly in the pitched destination. Chroma
occupies A/3. Copying each row into scratch and interleaving it back
moves that payload twice, each time reading and writing it. Ten-bit
planar luma occupies 2A/3 and shifts in place. The table excludes
validation reads on both layouts. See
[the VT reader](../../helpers/videotoolbox/src/picture.rs).

For the [pipe bridge](../../helpers/craft-hwencode/src/bin/hwencode-provider/picture.rs),
charge 4A for both sides of the exchange and another 2A for the pipe
writer through its kernel buffer. The planar reader places Y directly,
then interleaves the chroma scratch once (2A/3), shifting ten-bit luma in
place (4A/3). A retained repeat still costs the pipe writer 2A. The
separate MF whole-movie hold can omit later pipe writes after preflight.
Count unchanged full submissions there as fresh exchanges plus a comparison.
Exclude process-side reads, startup probes and device upload from this
boundary. The application writes borrowed planes directly on little-endian
hosts. Charge another 2A for the ten-bit swap on big-endian planar input.

For the final affine Normal draw, compare the whole sequence
from the backdrop onward. Fusing this draw into either packing kernel removes
the full float canvas write and subsequent read, 32 logical bytes per
pixel. A sole visible layer also saves the 16-byte transparent backdrop
read. The blank texture can still be allocated and bound. Multilayer
draws retain the backdrop read. The table starts at an already rendered
canvas and excludes these savings.

These are logical payload passes for the bundled VT helper at unchanged
dimensions. Exclude allocation zeroing, validation scans, control traffic,
padding, driver copies, cache effects and encoder reads. P010 has range
or alignment checks in export, host and helper. Other helpers may repack.
Mapping primary storage can be slow on discrete devices.

For resized output, replace 16 with 16 times the filter tap count
(4 low, 16 high) per output pixel. A temporary semiplanar copy adds 2A
to the corresponding lease column. If the control downloads an entire
3840×2160 RGBA32F source, the map spans 132,710,400 bytes. Packing to
1920×1080 maps 3,110,400 or 6,220,800 bytes. Those ratios of 42.67
and 21.33 apply to mapped spans only. Discard this comparison if the
control already downloads packed output.

Count every producer invocation, including any remaps. For F fresh
uploads and H retained submissions at fixed dimensions, exchange payload
averages A × F / (F + H) per displayed pixel. One upload serving ten
timestamps yields 0.15 or 0.30 B/px. Each fresh VT surface adds 4A of
logical delivery traffic. Retained submissions add no exchange payload.
Account for CPU fallback separately.

### Remaining copies by producer

Start at a completed image, count both ends of each explicit copy, and
stop before helper I/O. A transform has separate input and output traffic.
D is the pitched packed allocation divided by visible output pixels.
For planar output with sample width b bytes and visible dimensions W×H,
A = b × (WH + 2 ceil(W/2) ceil(H/2)) / WH. Use the actual padded
storage size for D. The on-device filter reads T logical float taps.
These formulas cover full aligned work unless indicated.

| Producer | Explicit copies | Logical producer B/px |
|---|---|---|
| CPU RGBA8 canvas to planar or surface | 0 | 4 + A |
| CPU float to byte RGBA then planar | 0, one RGBA8 intermediate | 16 + 8 + A |
| CPU float to packed surface or deep planar | 0 | 16 + A |
| GPU direct planar | 1 host | 16T + D + 2A |
| GPU staged planar | 1 staging, 1 host | 16T + 3D + 2A |
| GPU direct or staged lease | 0 or 1 staging | 16T + A or 16T + 3A |
| GPU temporary surface | lease costs plus 1 host | add 2A |
| GPU RGBA or matte | 1 host, optional staging | 28 direct, 36 staged |
| GPU VP9 colour plus alpha | 1 host, optional staging | planar formula with A = 2.5 and D including coverage for even dimensions |
| GPU float download before CPU fallback | 1 texture to staging, 1 host | 64 per source pixel before CPU work |
| Device-local compute consumer | 0 packed readback copies | 16 + D before consumer, no hardware encoder import |
| Held packed remap | 0 staging, 0 or 1 host | 0 for a lease, 2A for an owned result |
| Reuse of the same submitted picture | 0 producer | 0, account for helper delivery separately |

On odd mean-colour or VP9-alpha edges replace the one-tap pixel count
with four taps per chroma cell. For damage, charge actual kernel reads
and storage writes, both ends of each staged band, and the whole host
copy when owned. A remap still spans the entire buffer. Final GPU
composition fusion changes the texture inputs as described above.
A float fallback with crop, resize, effects or field weaving can add
further reads and writes. Decode, encoding, audio and file publication
are outside this producer boundary.

At 4K→1080p the float download costs 256 logical copy B/output pixel
before filtering. The aligned staged planar route instead pays 6 or 12
copy B/px, direct planar 3 or 6. The staged route still pays 64 or 256
filter tap B/px and a packed write. Cache locality, synchronization and
the CPU filter it replaces determine whether this saves any wall time.
A single extra 2A copy accounts for at most 6/256 = 2.35% of the float
control traffic if present. An RGBA8 round trip accounts for at most
8/256 = 3.13%. Park both as isolated 8% byte targets in this regime.
Likewise, even on unscaled UHD, removing planar row padding saves zero
when the rows are already aligned. These bounds say nothing about a
slow mapping wait or real bus bandwidth.

The historical 41 B/px estimate starts at footage decode and uses a
different pipeline. Its 12–16 B/px target assumes a byte canvas and a
fused sink. Here the final float texture read alone consumes 16 B/px.
Even perfect native import with one encoder read still costs 16 + 2A
at this boundary. Reaching 14 for plain opaque 8-bit footage requires
a different producer, for example decode write 1.5, warp read and byte
canvas write 5.5, canvas read and final plane write 5.5, encoder read
1.5. This branch cannot establish that budget or a cold 10× gain.

## Interpret the GPU interval

The movie renderer receipt subtracts counters captured at export context
creation from those at reporting. It includes Auto trials, even if CPU
won, and other work on the same GPU context. Isolate the export for
attribution. Unchanged or regressing snapshots yield no transfer line.

Float downloads include intermediate layers. Packed staging and owned host
copies each count payload once. A map request can be abandoned or expose a
lease without copying. Same-device surfaces count producer frames including
holds and abandoned tickets. They do not prove encoder import. View waits
and host copy durations sum across frames and can overlap. Do not add them
to each other or to sender elapsed time to estimate wall savings.

## Screen sender cost before native import

After an accepted hardware flush, look for `host nv12 surface preparation`
or `host p010le surface preparation` in the export receipt. The numerator
sums elapsed time on the single sender after acquiring a slot and before
sending its request. It includes retained-surface proof, sparse comparisons,
patch writes and full surface writes. Proof can consume time while writing
zero bytes. Explicit repeats and planar submissions only count toward the
input total. The denominator runs from first input preparation through
the accepted flush, including any rendering gaps. Use the raw nanoseconds
for comparisons. The 8% decision uses the unrounded ratio.

**Model, sustained UHD at 60 output frames/s.** Eight percent of the
16.67 ms frame interval is 1.33 ms. A full 3840×2160 frame carries
12,441,600 NV12 bytes or 24,883,200 P010 bytes. At that threshold a
sender writing every frame would need 9.33 or 18.66 GB/s of payload
throughput respectively. A sender share below 8% caps the gain from
removing that stage alone at less than 1.087× even with no overlap.

This is a screen for sender work, not a measurement of all copies.
It excludes input validation, patch discovery before submission, GPU
staging and helper-side import. Do not add overlapping stage durations.
Park direct import if an isolated end-to-end comparison finds less than
8% avoidable copy time or if conversion cancels the saving. There is
no measured hardware speedup here relative to 0.27.1.

## Native helper import hypothesis and disproof criteria

At baseline `457d853f9`, a sparse VT slot update can write just a few
blocks while the helper still imports every active Y and UV byte. A
retained repeat bypasses the import. Test whether removing those fresh
imports would save at least 8% of frame wall time before attempting a
native handle transport. Reject the accounting if a short write reduces
the helper's full read, a repeat adds bytes, pitch padding or the grey
probe enters the totals, or planar scratch is attributed to a surface.

Compare title and card holds with moving artwork and footage at HD and
4K, including Main10. Use demo and heavy scenes to expose overlap with
rendering. Keep direct mapping optional and compare like-for-like output.
Odd hardware dimensions and alpha fallback earn no import savings.
Park each regime below 8% exposed cost through drain. A fill interval
includes locking, validation and conversion and can overlap the sender.
It cannot establish a win by itself. No hardware result is available.

Use the [VT import receipt](../video-helper-protocol.md#videotoolbox-import-receipt)
to compare bytes read from slots with host bytes written. For one fresh
UHD P010 surface followed by nine repeats, expect 24,883,200 slot bytes
and zero scratch or repack bytes. Sending ten fresh surfaces, even with
sparse slot updates, raises the reads to 248,832,000 bytes. Compare
`fill_ns` separately with the host's first-input-to-flush interval.

## Prove it wrong

Compare staged and direct modes with and without leases on the same
host and adapter. Vary retention and resize separately. Alternate order
for at least five cold pairs per scene.
Keep depth, encoder, GOP, rate, quality, audio, concurrency and delivery
settings fixed. Include startup, drain, validation and publication.
Run diagnostics separately with
`RUST_LOG=effectcraft_gpu=debug,effectcraft_helper_host=debug`.
Use a fresh process or subtract cumulative counters on an isolated
context. The GPU record separates planar, resized planar, leased,
temporary, RGBA and VP9-alpha requests. Each path reports logical B/px
and copy B/px, including held remaps and abandoned work. Multiply
`staging_payload + host_payload` by two for copy traffic. Never add
`map_bytes` to it. Compare `TransferStats.frame_payload` against the
resized path to detect a return to full float downloads. It is a subset
of completed synchronous `float_payload`, which includes intermediates.
The corresponding pitched span is `float_map_bytes`. A top-level preview
on the same context can also contribute, so isolate the job. The temporary slot counters `copied_surface_frames` and
`copied_surface_bytes` distinguish pressure from planar fallback. The
bytes already count in both host reads and writes. The hardware receipt
reports retained submissions separately from full uploads. The helper-host
record times successful input writes excluding slot waits and control
sends. These intervals can overlap. Never add
them to infer exposed wall time. A zero mapping count proves no trial.

| Regime | Expected limitation or disproof |
|---|---|
| Demo and heavy effects | Draw or intermediate downloads may dominate. Count every fallback. |
| Static titles and cards | Compare shared pictures with identical independent allocations. Verify each timestamp. |
| Moving artwork and footage | Fresh frames expose the most producer copies. Decode uploads can dominate. |
| 4K | More bytes saved per frame. Compare discrete and shared memory separately. |
| Deep 10-bit | Check sub-byte ramps, CbCr order and all alignment bits. Include validation cost. |
| Resize under pressure | Hold two leases. Verify map spans, filter quality and every output size. |
| Alpha, odd dimensions, crop and fields | Preserve existing refusal or fallback. No credit for silently changed output. |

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

In [the archived fork run](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51940120036)
the H.264 null-helper moving trials spent at most 0.15/2.23 = 6.73%
of export time in the encoder stage. Moving UHD peaked at 0.17/3.40 =
5.00%. Even treating every busy encoder second as removable falls below
8% in those trials. Park encoder-side transport alone there. Cards UHD
reached 0.28/3.24 = 8.64% in one trial, so this argument cannot kill
it. A null helper emits no usable movie. No current timing, throughput
or quality result follows from these historical controls.
