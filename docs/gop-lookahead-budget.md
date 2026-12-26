# Shared lookahead watermark for closed GOPs

This experiment is off by default. Set `EFFECTCRAFT_SHARED_GOP_BUDGET=1` when starting a process that runs simultaneous exports. Only parallel closed-GOP schedulers participate. The serial path and the initial contiguous renderer probe do no speculative encoding.

## What it accounts for

Each scheduler normally stops adding future packets when its ready queues hold at least 64 MiB. The experiment also applies that watermark across participating schedulers in the same process. Each future packet costs the capacity reported by its codec plus one occupied queue slot. The charge ends when the scheduler removes the packet for the mux batch or abandons the queue.

A pass with optional frames reserves all remaining headroom before rendering. Only one such pass can be in flight across participating jobs, even if another queue drains in the meantime. The mutex protects only counter updates. A job denied the reservation still renders and encodes its required frame. Each passing job retains the original worker, frame and local byte limits. After encoding, the scheduler charges actual packet sizes and releases the reservation before calling the progress hook. Dropping a suspended batch, unwinding or returning an error releases the reservation and clears that scheduler's pending charges. A failed batch ends the stream.

The codec advances before the packet sizes are known, so one speculative pass can exceed the watermark. The reservation is the headroom claimed at admission, not a prediction of output size. The watermark excludes packets already handed to a mux batch, spare queue capacity, render surfaces, encoder working sets, cache, allocator and driver memory. Render-window admission remains separate.

## Hypothesis and rejection criteria

With four simultaneous schedulers, the old policy can admit optional work with nearly 256 MiB already queued and four passes still to charge. The experiment permits admission below 64 MiB globally with one pass still to charge. These are theoretical scheduling cases. They give no measured RSS or wall-time improvement. Small jobs can lose parallelism even when memory is ample.

Measure one, two and four concurrent long, high-detail quality exports in one process, including VP9 alpha, HEVC and AV1, short groups at the end and mixed job sizes. Compare with the same corpus with the environment variable unset. Record queue charges over time, peak process RSS, throughput and per-job wall time. Include single-group and serial controls. Reject for any progress or frame-order discrepancy, overlapping growth reservations, leaked charges, failure to cancel, incorrect output, or material throughput loss. Require full-scene correctness and before/after results before considering a default change.
