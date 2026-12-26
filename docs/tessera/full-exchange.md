# HEVC Main10 helper exchange

## Hypothesis

The v1 file exchange can carry every bit of planar Main10 input with its existing
slot lifecycle. An HEVC `main10` open sends `bit_depth: 10`. Each Y, U and V
sample occupies two little-endian bytes with its value in the low ten bits.
Stride and length count bytes, while plane dimensions count samples. The
existing 8-bit request omits the depth field. All results are unmeasured.

## Counterexample

A helper might advertise Main10 with depth 8 in one entry and depth 10 with
Main in another. Combining entries would let the wrong session open. Reusing
8-bit offsets for a valid Main10 job would overwrite chroma or packet space.
Passing a high-aligned P010 word through unchanged would also corrupt input.
Require one matching entry, validate sample counts and range before reserving
a frame, and charge actual bytes including alignment and drain space.

## Limits

This is a file copy across processes. Device packing, actual SPS validation
and provider rate readback belong to the helper and host. A successful file
exchange proves none of those or the quality or speed of hardware encoding.
Keep the existing input budget and bounded mode's two-slot maximum.

## Later rejection test

Send distinct luma and chroma ramps through reused slots, including 0, 255,
256 and 1023. Compare the bytes and strides independently at the receiver
and verify delayed output survives flush. Reject on a mixed capability match,
wrong-depth submit, clipped sample, budget overrun, stale frame or missing
packet. On real hardware also require the requested SPS and prepared rate
receipt before input, final byte reconciliation and independent decode.
