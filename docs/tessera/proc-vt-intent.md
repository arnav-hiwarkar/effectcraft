# Lane 9 — operator-calibrated VideoToolbox rate control

**Unmeasured.** An operator-selected quality point or an exact average with a
measured sample-size guard may prevent unexpected underspending. No speed,
size or decoded-quality gain has been established.

The standalone VT helper already probes one exact plan and reports prepared
properties and final totals. The host's v1 reader currently discards those
extensions. Its hardware request carries progressive limited 8-bit planes
and a fallback bitrate. It cannot express Main 10 or software CRF. Keep the
existing software path for those settings. Never infer a VT point from kbps.

A grey probe or the first GOP cannot predict a noisy tail or scrolling text.
Even matching byte counts can hide damaged detail. Bind the operator's
choice to the complete request, compare the prepared receipt and count
actual video samples, including delayed output. A refusal can use software
before submission. Later failure must abort staging without retry. A bad
calibration can still waste a whole export or degrade quality.

For later Mac trials, alternate five or more whole exports per codec at
1080p and 4K, including fractional fps, long holds, cuts, noise, small text
and a large delayed final sample. Use identical input planes. Compare video
payloads alone against measured software bytes. Reject guarded misses over
5%, mean PSNR loss over 0.5 dB on any matched scene, visible detail loss,
incorrect timestamps, seek or decode errors, or no median wall-time win.
Include startup, drain, publication and process-tree peak memory. Inject
wrong depth, ambiguous calibration, changed rate properties, missing final
totals, late byte drift and cancellation. Reject any fallback after input,
partial publication or damage to an existing destination.
