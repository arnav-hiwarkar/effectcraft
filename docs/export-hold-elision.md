# Reusing a held picture across GOP passes

## Hypothesis before implementation, base `457d853f9`

The ordinary GOP path shares inputs within a pass but discards them before
the next pass. Interleaved encoder lanes can therefore render and convert
the same title or card once per pass, even with a one-frame window.
Retaining one budgeted CPU picture for a structurally constant interval
should remove those draws and conversions while preserving every submission.

In the local export-pair scenes, title and cards move through frame 60 of
90. With one request per pass, the final pose could supply frames 61–89
from frame 60, or 29 of 90 requests in each scene. This is a prediction
from the scene definitions. The separate census and actual pass schedules
need measurement.

## Disproof

Reject on any false hold, including a changed plane, wrong order, missed
one-frame pulse, or reuse across a layer boundary or packing change.
Reject if either title or cards avoids fewer than 20% of requested renders
and conversions against the ordinary path. Count only additional skips
across passes, excluding existing within-pass sharing. Compare identical
requests and full planes with retention disabled. Include sparse and
reversed passes, singletons, and memory refusal.

Check demo, moving, footage and heavy scenes for regressions. Include 4K
cards under the picture budget, and verify alpha, 10-bit and odd padded
outputs stay on their existing paths. No speed, memory or coverage result
has been measured.
