# Explicit hardware video helpers

## Hypothesis before implementation

For one requested H.264 High or HEVC Main movie, a second explicitly trusted helper
may be available when the first cannot open the exact job. Trying them in operator
order before input could avoid a software fallback. The best case saves the
difference between that software export and the accepted export, less all startup
costs. A healthy first choice gains nothing. A series of refusals costs extra time.
There is no measured speedup, quality equivalence or evidence of independent
engines. The ordinary exporter stays on software.

## Failure cases

A path or API name proves no capability. Two API names can share a physical
engine. A usable device must advertise the requested capability in one entry,
accept the unchanged request and confirm hardware on the opened session.
The host must validate codec records and reordering before committing. A wrong
API, ambiguous device, refused session, crash, timeout or bad record may advance
to the next explicit path only during startup. Bound startup across attempts,
isolate crash accounting and discard each failed exchange. Cancellation stops
selection. If none qualify, report the reason and use the original software
settings. Keep the VT quality experiment exclusive to VT with exact readback.
Never translate that point into another vendor's scale.

After selection, one session owns every picture, timestamp, rate decision and
drain. A first-submit failure can already mean the helper consumed input.
Any such failure must abort and preserve the old destination. Never splice
streams, infer concurrency from slot count or substitute cached packets.

## Kill criteria

Reject the change if a helper starts without opt-in, a changed request is
accepted, a failed provider blocks an unrelated one, cancellation retries,
a rejected job receives a frame, or a post-submit error can publish a partial
movie. Withhold promotion without independent decode and seek, exact input
plane comparisons, matched-byte rate sweeps including worst-frame and chroma
loss, colour and timing checks, fault injection and end-to-end time and memory
measurements including the helper. The earlier virtual Mac trial saw files at
14.8–21.0% of software size and proxy PSNR losses up to 4.591 dB. Its faster
wall times cannot establish matched quality. See [the rate study](../vt-rate.md).
