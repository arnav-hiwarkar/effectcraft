# M5 vendor helper input on Linux and Windows

## Hypothesis and existing path

When the producer already has tightly packed NV12 or P010LE, passing those
bytes through the exchange should remove the helper's chroma interleave and
the Main 10 sample shifts. This is a source-level hypothesis. No builds,
device runs, quality comparisons or timings were performed.

The shared hwencode-provider starts one external encoder with automatic
conversion disabled. Its raw input is already NV12 for H.264 High and HEVC
Main, or P010LE for HEVC Main 10. The writer returns the picture vector on
acknowledgement. Previously even a producer with those bytes had to provide
planar Y, U, V. The helper reserved a second buffer for U and V at open,
read them separately from luma, then packed the pipe format on every frame.

## Contract and bounds

Each v1 hello encode entry advertises its own `surface_formats`. Keep the
existing open validation and live probe. After open, `encode.surface` takes
the same job, frame and slot as `encode.frame`, with `layout` in place of
`planes`. Alternate freely in one sequence. Read from the slot input offset
into the reusable pipe buffer. Both rows have width times component size in
bytes, with height luma rows followed by half as many interleaved UV rows.
NV12 uses bytes and P010LE uses little-endian words with bits 5 through 0
clear, including both chroma components. Check those bits before submission.

For N pixels the existing input region and picture each hold 3N/2 bytes
for NV12 or 3N bytes for P010LE. Allocate N/2 or N bytes of planar chroma
scratch only on the first planar request and reuse it thereafter. Retain
even 128×128 through 4096×2160, one to eight slots and the 256 MiB exchange
limit. Keep the same pipe acknowledgement, delay, packet validation, flush
and cancellation rules. Exchange I/O, P010 validation, pipe writes and any
device upload remain. Driver traffic is unknown.

## Counterexamples, risks and kill criteria

A limited BT.709 Main 10 picture says nothing about HDR. Padded rows, VU
order or low-aligned planar data can occupy a plausible byte count. A low-bit
check alone cannot detect every mislabeled buffer. The producer must supply
the negotiated tight 4:2:0 layout and colour, with alpha already resolved.
This extension adds no HDR, alpha or 4:4:4 support. Moving a repack upstream
could erase any end-to-end benefit.

Reject the path on any difference from the planar pipe bytes for equivalent
ramps, chroma edges or composited pixels, any accepted bad depth, alignment
or slot, or any change in mixed-input ordering, timing, IDR boundaries,
error handling or drain. Exercise short reads and stale slot reuse. Compare
paired full exports on each device before claiming a win. Drop the speed
hypothesis if producer costs or validation consume the savings.
