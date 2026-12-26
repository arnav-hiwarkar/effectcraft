# Delivery contracts and packed hardware input

The hypothesis is that preparing a provider's native layout directly from
an opaque composited image removes the intermediate byte RGBA buffer and
the helper's per-pixel reformat. The previous path already accepts mapped
GPU planes. Retain this fast path where available. Direct host packing
does not remove the float source, kernel copies, helper process, hardware
upload or the need for CPU work on a declined GPU map.

A ten-bit container with an eight-bit source can require byte-grid rounding.
Use direct P010 only for genuinely deep input. Reject mismatched geometry,
colour spaces, odd sizes, extra channels, fields and unsupported layouts.
An adapter must advertise the corresponding per-frame transport within
the same matching capability. Failed preparation can use the original
packer. Submission errors are terminal even if no packet has arrived.

Keep vendor controls and calibration in the native adapter. Generic export
needs only the confirmed quality scale, requested depth, returned headers,
frame contract and observed inputs. The declared quality value describes
a control, never a measured quality. Count logical submitted payloads,
distinguish their layouts, and distinguish those bytes from bus traffic.
A nominal limit of 12–16 bytes per pixel cannot cover reading a materialized
float RGBA image and writing any nonempty output.

Reject on any incorrect code, range, alpha, dither, depth, lifetime, reordered
frame or unsupported request. Compare the same input across fallback, direct
and GPU routes, including asymmetric chroma, partial opacity, held frames
and cancellation. Measure the complete job on ten or more scene classes,
with separate small and large machines, quality and peak resident memory.
All performance, compatibility and visual results here are unmeasured.
