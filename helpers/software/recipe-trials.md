# Installed libaom and Kvazaar trial

## Hypothesis before implementation

At 3840×2160 with one encoder worker, four libaom tile columns
cannot run concurrently. Limiting optional columns to the worker
budget may save tile boundaries and bytes. Keep row threading and
the existing width ceilings. Compare native and FFmpeg libaom
separately, using the same requested speed and rate on each side.

Kvazaar fast and B8 currently leave threads to the executable. A
four-worker comparison can therefore time an unconstrained anchor
against a constrained candidate. Give each recipe the requested
budget or its smaller explicit layout budget. Skip encoder PSNR and
the optional encoder information SEI consistently across recipes.
Measure quality from independent decodes and count all payload bytes.

## Counterexamples and rejection rule

A busy 4K pan may benefit from separate tile work or change CBR
allocation with fewer boundaries. A title with a small coloured
stroke may lose detail even when pooled luma improves. A six-frame
Kvazaar candidate with unchanged decoded samples, 3% more bytes and
longer adapter time passes the old 5% size guard. Reject such a
joint regression per scene even inside the quality tolerance.

Treat the synthetic comparison as a veto only. Startup and scheduling
can dominate a single short run. Before drawing conclusions, repeat
paired runs with alternating order on the same pinned binaries, worker
budget, frame clock, GOP and input. Compare actual bytes and wall time
at overlapping decoded quality across rates on demo, title, cards,
moving graphics, footage, heavy compositions and 4K. Include real
footage alongside proxies. Keep the per-plane and worst-frame guards.
No automatic routing, quality equivalence or speed claim follows.

These recipes use opaque limited-range BT.709 8-bit I420. Exclude
alpha and 10-bit input. Only the existing native AV1 fixed super-resolution
path accepts odd sizes. Keep its full input geometry and compare it
separately. Binaries and licence review remain with the operator.
