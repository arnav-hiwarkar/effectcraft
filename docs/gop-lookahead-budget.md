# Shared lookahead watermark for closed GOPs

This experiment is off by default. Set `EFFECTCRAFT_SHARED_GOP_BUDGET=1` when starting a process that runs simultaneous exports. Only parallel closed-GOP schedulers participate. The serial path and the initial contiguous renderer probe do no speculative encoding.

## What it accounts for

Each scheduler normally stops adding future packets when its ready queues hold at least 64 MiB. The experiment also applies that watermark across participating schedulers in the same process. Each future packet costs the capacity reported by its codec plus one occupied queue slot. The charge ends when the scheduler removes the packet for the mux batch or abandons the queue.

A pass with optional frames reserves all remaining headroom before rendering. Only one such pass can be in flight across participating jobs, even if another queue drains in the meantime. The mutex protects only counter updates. A job denied the reservation still renders and encodes its required frame. Each passing job retains the original worker, frame and local byte limits. After encoding, the scheduler charges actual packet sizes and releases the reservation before calling the progress hook. Dropping a suspended batch, unwinding or returning an error releases the reservation and clears that scheduler's pending charges. A failed batch ends the stream.

The codec advances before the packet sizes are known, so one speculative pass can exceed the watermark. The reservation is the headroom claimed at admission, not a prediction of output size. The watermark excludes packets already handed to a mux batch, spare queue capacity, render surfaces, encoder working sets, cache, allocator and driver memory. Render-window admission remains separate.

## Hypothesis and rejection criteria

With four simultaneous schedulers, the old policy can admit optional work with nearly 256 MiB already queued and four passes still to charge. The experiment permits admission below 64 MiB globally with one pass still to charge. These are theoretical scheduling cases. They give no measured RSS or wall-time improvement. Small jobs can lose parallelism even when memory is ample.

Measure one, two and four concurrent long, high-detail quality exports in one process, including VP9 alpha, HEVC and AV1, short groups at the end and mixed job sizes. Compare with the same corpus with the environment variable unset. Record queue charges over time, peak process RSS, throughput and per-job wall time. Include single-group and serial controls. Reject for any progress or frame-order discrepancy, overlapping growth reservations, leaked charges, failure to cancel, incorrect output, or material throughput loss. Require full-scene correctness and before/after results before considering a default change.

## Encoder and decoder memory

A separate native experiment, `EFFECTCRAFT_GOP_RAM=1`, uses a quarter of the job's reported free RAM, up to 2 GiB, for independent GOP working sets. Unset it to restore the fixed 320 MiB estimate and serial movie reads. Unknown free memory also uses that fallback. The estimate covers 40 bytes per padded output pixel, doubled for VP9 alpha, plus 40 bytes per source pixel for movie decoding. This is a scheduling estimate. It cannot enforce an RSS ceiling. The existing group, thread, CPU frame and 16-lane limits still apply.

Only strict CPU jobs without an accelerator, proxies, variable cuts or shard dispatch can split a single native movie across decoders. Each extra lane opens the same path and playback clock, checks the original file size and modification time, and disables frame caching and read-ahead. A failed check leaves the export serial. Keep source files unchanged during export. Continuous H.264 and bitrate controllers retain their history. AVC and bitrate AV1 can split only when the caller already requested independent even groups. Enable debug logging for `effectcraft_export` to inspect the memory sample, estimated width and decoder fallback.

With two available workers and at most 57,600 output pixels (320×180), the trial keeps movie reads serial. Short output groups can make both decoders rebuild the same source history. Count one debug record containing `small_cpu_declines=1` per job where this guard prevented fanout. Admission and replay share the count. Generated frames remain eligible.

To check for duplicate software decoding, isolate one input movie in a fresh process and enable trace logging for `effectcraft_media::packet_decode`. Each record identifies a successful packet submission by process-local cursor, track and zero-based packet index, with packet and target timestamps in track units. Count repeated indices across cursors separately from repeats within a cursor. Compare with the flag unset at the same output key interval. Independent output groups can still share source dependencies, especially when several groups start between input sync samples. A submission can yield zero or more pictures. The trace excludes hardware and other decoder routes. Disable tracing for timing runs.
