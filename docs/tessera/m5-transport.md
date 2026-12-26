# M5 video helper transport

## Hypothesis and source finding

An encoder that accepts tightly packed NV12 or P010LE can consume an already
interleaved picture without the producer splitting chroma into two planes for
transport. Today `video/client.rs` writes three planar regions and
`video/wire.rs` describes them in every frame request. The same input slot
holds exactly the bytes needed for a tight Y plane followed by interleaved UV.
`video/jobs.rs` already tracks the slot until its ordered packet reply.

## Counterexample and risks

The same byte count also fits planar YUV. Reading low-aligned Main10 codes
as high-aligned P010 changes the image. A device can advertise P010 on a
different profile or rate mode, and a Main10 session alone says nothing about
HDR. Require one matching capability and the limited BT.709 job contract.
Reject wrong lengths and nonzero P010 padding before reserving a frame.
The transport cannot infer chroma order from arbitrary bytes. Producers
must supply U then V, with no row padding.

## Optional v1 request

An encode entry in `hello` can include `"surface_formats":["nv12"]` for
8-bit input or `"surface_formats":["p010le"]` for HEVC Main10. The field
defaults to an empty list. `Opened.surface` reports whether a matching
entry on the selected device advertises the layout for the job.
`VideoHelper::submit_surface(job, bytes)` writes at the slot's input offset
and sends a request like this one.

```json
{"op":"encode.surface","job":1,"frame":0,"slot":0,"layout":"nv12"}
```

The layout replaces the plane descriptors for this picture only.
`encode.frame` can follow in the same job and retains its original packing,
including low-aligned Main10. Both requests receive `encode.packets`.

## Bounds and failure handling

Keep v1 open and planar requests unchanged. Each surface uses one existing
slot and one exchange file write of 3/2 bytes per pixel for NV12 or 3 bytes
per pixel for P010LE. Both rows have the luma byte stride. P010 validation
reads the low byte of every word. There is no extra frame allocation.
The existing limits of eight outstanding pictures and 256 MiB of input
apply across both operations, with at most two slots for bounded opens.
The helper can still copy to independently pitched device planes. Driver
traffic is unknown. No speedup or zero-copy handoff has been measured.

A local request error leaves the frame number available. After submission,
use the existing reply, timeout, cancellation and flush rules. A provider
refusal ends the job. A protocol violation stops the helper. Neither case
retries the picture in another layout.

## Kill criteria

Disable this path for any byte or timestamp discrepancy through slot reuse
and flush, cross-entry negotiation, premature slot reuse, or regression in
legacy planar jobs. Compare ramps and chroma edges against the planar
conversion on each provider before deployment. Reconsider the optimization
if validation and file traffic outweigh the avoided packing work.
This lane is source only. The integration cases have not been run.
