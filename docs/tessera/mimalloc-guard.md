# Linux export allocator experiment

**Unmeasured on this branch.** The hypothesis is that recycling large Rust buffers saves enough page faults to improve a fresh CPU export. The cost may be resident pages held after a frame is freed. Reject a run on any peak above 120% of its paired system baseline, unavailable telemetry, incorrect output or a lost speed advantage. An earlier unconditional allocator experiment had reported memory regressions over that limit.

## Opt in

The optional Cargo feature `mimalloc-export` adds the Linux executable `effectcraft-export-mi`. Only that Linux CLI executable installs mimalloc. The normal Linux CLI stays on the system allocator even with all features enabled. The experimental executable requires a positive system peak in KiB and accepts only a strict, unsegmented, one-shot `render --out` job. Missing, malformed or overflowing baselines are usage errors.

Both the system measurement and the guarded export reject deadline proxies
and `--allow-missing-effects` before loading the project. Run proxy jobs
separately with the ordinary CLI and omit `--peak-rss`.

The separate `mimalloc-native` feature selects the allocator for the desktop
application or the ordinary CLI outside Linux. Linux desktop builds can also
opt in. This switch affects the entire process, including long-lived workers.
These builds lack the one-shot Linux peak guard. Track peak and retained
memory across repeated jobs before considering any default change. Web builds
and default builds retain their existing allocators.

For a future paired run, build both executables together and give each a fresh output path. The example uses a shell and jq to transfer the successful baseline.

```sh
set -eu
cargo build --release -p effectcraft-cli --features mimalloc-export --bins
EFFECTCRAFT_STAGE_CREDITS=1 target/release/effectcraft-cli render --demo --out system.mp4 --peak-rss --json > system.json
peak=$(jq -er '.memory | select(.allocator == "system" and .status == "baseline") | .peak_kib' system.json)
EFFECTCRAFT_SYSTEM_PEAK_KIB="$peak" target/release/effectcraft-export-mi render --demo --out candidate.mp4 --json > candidate.json
```

The system run above enables the same automatic [stage credits](proc-credits.md)
as the guarded binary. To isolate the cost of the governor, also time an
ordinary system run with automatic stage credits off. The guarded binary
always applies the sampled RSS ceiling. Compare the actual batch widths,
renderer, encoder and reuse decisions before attributing a change to the
allocator.

The baseline is supplied by the operator. The binary cannot verify that it came from the same job. Match the build, machine, worker count, project and source revisions, settings, cache state, destination conditions and backend. Use separate empty cache directories for cold trials. Pair repeat exports separately. An inflated or stale baseline invalidates the comparison.

## What the guard covers

- The receipt appears as `memory` in JSON or a `memory:` line on stderr. It reports Linux process `VmHWM` in KiB from startup through queue drain and cache flush. External encoder processes, device memory and work after this point are outside the metric.
- The candidate computes `limit_kib = system_peak_kib + floor(system_peak_kib / 5)`. Equality is allowed. The frame window uses the smaller of the normal byte budget and the remaining headroom against the recorded peak. The effective estimate is `batch_budget_bytes`, null if no frame window was requested. A one-frame floor remains. Already released pages can make admission conservative.
- Each guard sample also caps new shared credit grants by the remaining peak headroom. Before the first sample, on telemetry loss or at the peak limit, no positive grant fits. Charged buffers may already be resident, so a later sample can count them again. This can inhibit extra work without interrupting an admitted batch.
- Both receipts include `memory.credits`. Compare simultaneous `peak_bytes`, individual `stage_peak_bytes`, `denied`, `busy` and `fallbacks`. Individual peaks may occur at different times. Check that `live_bytes`, `unfunded` and `fallback_bytes` return to zero at drain. Explicit users may hold credits even with automatic admission disabled.
- The process checks before startup of the render, while waiting, on batch progress, inside the publication and rollback path, and at drain. Losing the reading or exceeding the limit is sticky. A refusal returns a failure status with `unavailable` or `exceeded`. An unrelated export error can still have `within_limit`. Require a successful exit and a complete output.
- This is cooperative. A single allocation can overshoot, and an OS kill can preempt reporting. Publication checks use the existing cleanup and replacement journal. A violation first detected after the journal closes fails the run and may leave a completed output. Keep experimental outputs separate. There is no automatic retry or mid-process allocator switch.

### Cancellation and completion

Only the guarded executable starts a monitoring thread. It samples while the
native queue runs, independently of progress writes, and requests cooperative
cancellation on refusal. The polling interval is 25 ms. Scheduling and work
between cancellation points can delay a stop. An unread stderr pipe can still
hold up the CLI itself. The monitor exits on worker completion or disconnect
and is joined before the final sample. Its own memory counts toward the peak.

The first refusal determines `memory.status`. If RSS crosses the limit first,
`first_excess_kib` records that sample. A later telemetry failure sets
`telemetry_lost` without hiding the excess. When telemetry fails first, the
status remains `unavailable` even if a later reading exceeds the limit.
`peak_kib` keeps the largest available reading. A queue error and the guard
reason can both appear in the error message. Measured exports defer the CLI's
`done:` and final progress lines until the drain check succeeds.

## How to disprove the hypothesis

### Single-export admission (unmeasured)

The queue count alone can admit a deadline job that publishes proxies before
delivery. Its process peak can include earlier passes and inflate the 120%
ceiling for a later comparison with a single delivery. Allowing missing effects
can also change the workload while still producing a successful receipt.

Try a deadline with a proxy and, separately, a render with
`--allow-missing-effects`. For each, use the system CLI with `--peak-rss`
and the guarded executable with a valid baseline and no `--peak-rss`.
Loading the project, publishing a file or returning a usable peak would
disprove strict admission. An ordinary unmeasured deadline render should
still publish its proxy, and a strict single delivery should remain eligible.

### Paired measurements

First use a 1 KiB baseline against an existing file. Expect a refusal, a peak above the limit, and the original file intact. At the arithmetic boundary, a 1003 KiB baseline admits 1203 and rejects 1204. A later lower reading must preserve the rejection. Simulate missing telemetry and verify that no later successful read clears the error.

For each regime alternate the two process orders, measure external elapsed time, minor faults and peak RSS, then compare per-scene medians, geometric mean speedup, worst regression and all refusals. Retain failed rows. Compare decoded frames, alpha, depth, dimensions, timestamps and audio. Investigate any byte differences for a deterministic encoder.

| Regime | Expected leverage and reason to reject |
|---|---|
| Demo and heavy effects | Mixed or compute-bound. The saved faults may be smaller than the cost of narrower batches. |
| Title and cards | Held frames may already escape most allocations. Compare animated cards separately. |
| Moving and 4K | Strongest candidate for page reuse. Repeated large surfaces can also exhaust headroom in one batch. |
| Footage | Decode and cache residency compete with the allocator. Count child processes separately. |
| Alpha and 10-bit | Wider surfaces increase the cost of one frame. Verify transparency, deep values and output profile independently. |
| Odd geometry | Check crop, padding, stride and the final row against the same format on the ordinary CLI. |

A tenfold gain from page reuse alone would require eliminating at least 90% of baseline elapsed time. Look for that only in a demonstrated page-fault or reclaim bottleneck. More retained pages can worsen reclaim. No broad cold-export speedup is established.

## H04 three-arm screen

Use a clean Linux checkout and both executables from the same build above.
Record the source commit and executable hashes at build time. Keep input
projects and their media immutable. The runner checks the executable and
project hashes before every launch. It trusts the builder's commit attribution
and does not fingerprint external media.

```sh
dir=target/release
printf '{"commit":"%s","stock":{"file":"effectcraft-cli","sha256":"%s"},"mi":{"file":"effectcraft-export-mi","sha256":"%s"}}\n' \
  "$(git rev-parse HEAD)" "$(sha256sum "$dir/effectcraft-cli" | cut -d' ' -f1)" \
  "$(sha256sum "$dir/effectcraft-export-mi" | cut -d' ' -f1)" > "$dir/build.json"
python3 -B bench/allocator_ab.py "$dir/build.json" corpus/*.ecproj > h04.jsonl
```

Use the full generated census, including cards4k, moving4k, demo, title,
grid, footage, mattes, motion blur, odd dimensions and heavy scenes. Provide
one default composition per project. Retain rejected rows. Every project runs
RGB PNG, RGBA PNG and H.264 separately. Each of six repetitions starts with
empty per-arm disk caches, then repeats each job against its own cache.
Both use fresh processes. Cold refers to the application cache only.
Iterative means an unchanged project with a primed cache. Check reused frame
counts before inferring cache hits. Cuts-only and hardware are unmeasured.

The third arm runs the stock CLI with `EFFECTCRAFT_PNG_RGB_ARENA=1`.
Only 8-bit RGB PNG packing can reuse scratch. Idle capacity is bounded to
64 MiB per job, in addition to live buffers. Idle slots hold retain credits
when stage metering is active. Inspect stderr hits, process peaks and
minor faults. A 3840×2160 RGB buffer holds 24,883,200 bytes. Two fit at
that capacity. Reuse still writes every pixel. RGBA PNG and H.264 are
negative controls. The stock run always precedes mimalloc to seed its
guard. Arena position rotates. Guard overhead and admission changes are
part of the measured executable comparison. Order and filesystem warmth
can bias small differences.

With the arena enabled, set `EFFECTCRAFT_PNG_ARENA_HEADROOM=1` to count
live export windows against the finite session budget when returning
scratch. This defaults off. If cached bytes including the returned buffer
plus the window snapshot exceed the budget, log the refusal and release
the buffer. The next frame may need a fresh allocation. This check leaves
existing slots and render widths alone. It cannot bound later growth or RSS.

Require identical file names, counts and bytes across arms, repeats and
cache states. Process wall includes startup and drain. Faults cover waited
children. VmHWM covers only the CLI. Evaluate each scene and regime separately.
A qualifying arm needs at least five trials, median paired stock/arm wall
ratio ≥1.15 and every arm/stock peak ratio ≤1.10. Prefer qualifying mimalloc.
Otherwise divide the median fractional stock wall saved by arena by the
corresponding mimalloc saving. Kill arena below 50%. Withhold promotion
without a positive denominator or observed reuse in every trial. A guard
refusal invalidates the comparison. No automatic change to defaults.
