# Arena 4 — direct NV12 and P010 host surfaces

Base `0b0298e95`. Source only. Speed and memory effects are unmeasured.

## Hypothesis and finding

Writing each 2×2 cell over the composition background straight into a borrowed
Y plane and interleaved CbCr plane can remove a full planar allocation and its
subsequent copy into a host surface. NV12 can also avoid materializing RGBA8
while keeping the byte RGB rounding and optional position-dependent dither
of `Yuv420::over`. P010 must follow the float RGB path in
`crates/export/src/deep.rs`. Its planar Main10 packer already avoids byte RGB.

For even images the input alone is 16 B/px of premultiplied RGBA32F. Active
writes add 1.5 B/px for NV12 or 3 B/px for P010. A planar temporary would add
another 3 or 6 B/px for its write and read. A full RGBA8 round trip would add
8 B/px where still present. These are logical bytes, excluding padding, cache
effects and any later transport. **INCORRECT** to claim 12–16 B/px total
from this input. That target would need a different boundary, for example
fusion with the producer before it stores the float frame.

The independent Arena A review found a one-pixel falsifier. RGB (166,168,0)
on the byte grid gives Y=150 at eight bits. Widening that gives 600 instead
of the ten-bit 598. Two different float greys can also share a single RGB8
bin. A 9×3 NV12 picture needs ten active UV bytes on each of two rows.
A pitch of nine would overwrite the next row. Reject any invalid layout
before either plane changes.

## Host contract and scope

Use `effectcraft_raster::yuv::surface::Surface::write_over` on an already
rendered progressive RGB output in Rec. 709 transfer space. Pass its opaque
background in the same space. Supply the actual negotiated dimensions,
colour tags and separate, exclusively borrowed byte slices starting at each
plane's first sample. Split any common allocation at validated offsets.
Select `Format::Nv12 { dither }` with the job's byte RGB dither policy or
`Format::P010Le` for deep float input. The latter writes ten-bit samples in
bits 15 through 6 of little-endian words. It cannot recover precision already
lost upstream. Do not substitute it for byte-derived `Codes420::Ten`.

Only limited range and H.273 primaries, transfer and matrix all equal to 1
are accepted. No transfer conversion, resizing, field weaving, codec padding
or VP9 mean-colour conversion occurs. Each row needs width samples for Y
and twice ceil(width/2) samples for UV, at independent byte pitches, with
ceil(height/2) UV rows. P010 pitches must be whole words. Partial cells
average only visible pixels in raster order. Leave row padding untouched.
A consumer requiring even dimensions must still refuse odd jobs.

**NOT DONE** — no host selection, encoder, GPU or helper transport changes.
The v1 helper takes separate eight-bit planes. Treating them as a surface or
sending P010 to that session would be **BROKEN**. Only use a future negotiated
consumer that accepts this layout. Retain the baseline on pre-submit refusal.
The synchronous writer owns no queue, waits or leases. The host must keep
job cancellation, deadlines, progress, timestamps, consumer release, drain
and publication checks, and abort on failure after submission.

## Kill test for later

Compare every active byte against interleaved `Codes420::Eight` output with
dither both ways, and every unpacked P010 sample against RGB
`Source::pack::<2, 2>` at identical geometry. Reject one differing code,
nonzero low bit, Cb/Cr swap, changed padding, partial write on refusal,
colour tag drift or alpha mismatch. Include the half step, sub-byte ramps,
saturated edges, transparent and fractional coverage on coloured backgrounds,
non-finite and extended samples, single and odd sides, unequal padded pitches,
short final rows and overflowing extents.

**INSUFFICIENT** — no compilation, parity, device or timing evidence.
[Earlier export evidence](../../EXPORT-EVIDENCE.md) recorded a 0.9600×
first-export geometric mean on different builds with unmatched settings.
It cannot establish a gain here. After wiring, require actual path counts,
allocation and copy traces, independent decode and seek, matched settings,
five paired cold trials per scene, process-tree peak memory and worst
regression. Reject promotion on hidden repacking, a failed quality or job
safety gate, or no repeatable whole-export benefit.
