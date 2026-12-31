# Stage byte credits for export admission

## Hypothesis and source findings

Unbuilt and unmeasured. A native export may reduce peak memory by fitting
its render batch to the remaining capacity at each stage before starting
work. Concurrent exports and extra retained buffers would compete for the
same credits. A permanent one-frame window can sacrifice overlap.

On base `b8ec419e2`, `admission::reserve` accounts for float surfaces and
conversion, including movie overlap. It grants at least one frame even
above the shared estimate. Sequence, GIF, ISO movie and both WebM paths
keep a window through their batch loops and final writes. WebM collects
packets across partial batches until the **original** group ends. MP4
can delay output and render the next batch beside the encoder. The GOP
queue separately reserves a watermark before packet capacities are known.

## Objection and design

Two jobs can hold the last inputs while each needs more space for output.
A delayed encoder can need several submissions before releasing anything.
Reserve a complete vector in one nonblocking attempt before dispatch.
Include overlapping inputs, drain allowance and whole WebM group storage
even after cutting the batch. Keep the grant until the window drops. Never
wait for a callback or resize live work on a budget cut. Extra work must
acquire its own capacity before allocation and retain the permit until the
last consumer retires. Fall back immediately when it cannot do so.

Native exports with `EFFECTCRAFT_STAGE_CREDITS=1` and all guarded Linux
exports try smaller batches down to one. WASM keeps ordinary admission.
The original group clock, tail and replay boundaries survive a smaller
batch. A window can still run one frame at a time if the vector fails.
While that exception lives, subtract its estimated bytes from the shared
and individual stage limits. For example, zero mux credits can force a
borrowed WebM packet and still leave room for a buffered writer. If the
estimate overflows, exceeds the window ceiling or cannot be recorded
immediately, refuse new credits until that exception retires. Existing
owners keep their grants through drain and cancellation.

## Native integration

Automatic admission and explicit `credits::try_acquire(stage, bytes)` or
`credits::try_acquire_set(&[(stage, bytes), ...])` share one process pool.
The flag controls automatic admission only. Explicit requests always
enforce the pool even when the automatic path is off. Reserve **additional**
storage only. Never require a second grant to drain an admitted window.

The aggregate starts at `CACHE_BUDGET` (512 MiB). The session accountant
and, for windows, the existing free-memory estimate can reduce it.
`set_limit` and `set_stage_limit` change future admission. Stages initially
share all available bytes. `Permit::shrink_to` returns storage already freed.
`receipt()` counts attempts across jobs. Its `limit` is the configured
pool ceiling. Stage minima sample remaining room on successful grants.
Refusal counts include attempts at larger batches before a smaller grant.
Contention and whole-window fallback have separate counters. The current
`unfunded` count includes all progress exceptions. Only priced exceptions
contribute to `fallback_bytes`. Both should return to zero at idle.

When automatic metering is active, a process resource request with a byte
estimate also needs encode credits. Denial returns provisional worker and
session slots immediately. The separate `EFFECTCRAFT_PROCESS_RESOURCES=1`
switch still controls automatic movie worker and helper admission.
Shared frame reuse reservations take retain credits once per owner, so
sharing a seed or replacing a slot keeps the charge until the last reference
drops. Cache accounting and existing per-feature caps still apply.

### Cache headroom at dispatch

Native exports can set `EFFECTCRAFT_EXPORT_MEMORY_GOVERNOR=1` independently
of stage credits. It defaults off. Before reserving a multi-frame render
window with a finite session budget, sample the registered cache bytes.
Limit shared render reservations to the smaller of the existing ceiling
and the session budget left after that sample. Log any reduction. For
example, with 384 MiB cached under a 512 MiB budget, 128 MiB remains for
all render windows. A lower free-memory ceiling already reflects those
caches. Retained buffers can also hold stage credits, so the stage pool
keeps its existing ceiling.

With the switch set at startup, stores that otherwise stay outside the
common budget register with it too, and so count in the sample:

| Store | Charged | Under pressure |
|---|---|---|
| Animated GIF and WebP (`Animated images`) | Frame bytes by its headers before a decode starts, then what it holds | Dropped by value once unused for two seconds |
| Closed-GOP lookahead (`Export packet queues`), only with `EFFECTCRAFT_SHARED_GOP_BUDGET=1` | Queued packets and the claim of the pass being encoded | Never dropped |

Help ▸ System Compatibility Report lists each by that name. An animation
that still does not fit after the caches gave way decodes anyway and logs
the overrun. An animation purged or forgotten during its decode loses its
charge early. Not registered: WebAssembly instances, `sampleImage` results,
roto state and GPU pools. GPU pools are device memory with their own cap;
adding them here would count unified memory twice.

This snapshot cannot bound later cache growth or RSS. The one-frame
progress exception still applies even when caches exceed the budget.
When the governor samples caches, it logs one progress exception per
reservation whose first frame exceeds the remaining shared room after
other live windows. An exact fit and a later stage-credit decline do
not count as this exception.

Remux and single-frame requests skip the sample. When enabled, the governor
logs one decline per such admission, including when screen mode is on or the
budget is unlimited. A single-frame remux counts only as remux.

With the process-wide `EFFECTCRAFT_VP9_SCREEN=1` switch enabled, every
native multi-frame render declines cache headroom and logs the conflict
when both flags are set.
Even a smaller PNG reservation can free enough shared capacity to enable
VP9 display packets for repeated colour or lossless alpha frames in a
concurrent export. The existing memory and scratch limits still apply.

With screen mode off and an unlimited session budget, the governor logs
one decline per native multi-frame render admission and skips the sample.
The ordinary free-memory ceiling still applies.

With screen mode off, a narrower window may reduce overlap for the whole
export even if the caches empty soon after.

### Strict windows on guarded Linux exports

Set `EFFECTCRAFT_EXPORT_STRICT_WINDOW=1` only with the
[Linux peak guard](mimalloc-guard.md) and VP9 screen mode disabled.
This experiment defaults off. On Linux it takes precedence over
`EFFECTCRAFT_EXPORT_MEMORY_GOVERNOR` and fails admission if either
prerequisite is missing. Other platforms keep the existing policy.

Before dispatch, the exporter samples the process high-water mark and
tries smaller batches until the full stage estimate fits both the shared
window budget and the stage pool. Each ledger covers the same window.
Adding their live counts would charge its storage twice. A finite session
budget also covers registered cache holders. Reuse holders check published
windows after registration, and the window checks holders again after
reservation. A refusal at width one, including pool contention or a remux
that cannot fit, returns an export error without a progress exception.
The original movie group still determines audio and mux boundaries.

A grant lasts for the window's lifetime. Subsequent RSS samples can close
future grants or stop export through the existing guard. They cannot revoke
buffers already in use. Codec allocations and later cache growth can still
push RSS over the limit. Compare output bytes and measured peak RSS against
the same export with this flag unset before drawing performance conclusions.

### Stage estimates

The window splits the float estimate between source and composition,
prices conversion, encoder input and pending output at four channels
rounded up to whole bytes per sample, and allows one extra delayed input
and packet for H.264, HEVC and AV1 in MP4. WebM reserves the whole group's
packet estimate. Movies allow one write buffer, sequences one per frame.
These are deliberately conservative estimates of ordinary buffers. The
extra picture is only an allowance for delay. Provider queues may be deeper.

## A pressure counterexample

For an uncropped, progressive 3840 × 2160 HEVC Main 10 frame with no
resize, the model prices two float surfaces at 32 bytes per pixel plus
six eight-byte pictures for conversion, encoder input, pending output
and writing, including delay. That is 663,552,000 bytes at batch size one,
above the default 512 MiB. This is an estimate. Even a low observed RSS
can coexist with a fallback, serial work and lost reuse. Compare pressure
and unconstrained runs separately. A tenfold wall win from avoiding reclaim
alone would require at least 90% of baseline time to be avoidable reclaim.

## Animated content inside a frame

Moving a layer and changing the shape or text inside it have different
memory costs. For changing content, the compositor needs the union of the
sample windows before accumulating pixels. It can hold evaluated paths or
glyphs until then and paint one sample at a time. The samples retain their
original order, including blank times in the denominator. A changing raster
scale or an excessive union still selects the center-time source.

This policy applies independently of the process governor. A raster below
64 KiB stays in pixels. Larger samples defer painting only if the geometry
estimate is less than a quarter of their pixel bytes. Text documents with
style runs or variable font axes stay eager by default. A mixed shutter
can retain several eager pictures alongside the current deferred sample. Geometry,
paint scratch and the union still need memory, and the process receipt
does not measure them.

Set `EFFECTCRAFT_STYLED_SHUTTER=1` before launch to try deferred painting
for styled text in this same shutter path. After layout and animation,
each eligible sample keeps its placed glyphs and paint order and drops
the document’s heap allocations. The estimate counts the plan and the
capacities of the glyph and outline buffers. This changes storage only
within the shutter. It adds no cache entries across edits.

With `RUST_LOG=effectcraft_cover=trace`, `cpu_styled_shutter` reports
`disabled`, `small`, `geometry` (too large) or `deferred` per styled
sample with a raster window. A zero `plan_bytes` means the renderer skipped
the estimate. A rejected union logs `cpu_content_shutter` with
`outcome=center_fallback`. Plan bytes exclude paint scratch, cached masks
and the accumulator. Measure process peak and whole export time separately.

For example, sixteen 3840 × 2160 float RGBA sources occupy about 2 GiB.
One such source needs about 127 MiB. With an equally sized accumulator,
changing seventeen live images to two would reduce those pixel bytes by
8.5×. This arithmetic assumes every sample qualifies. It predicts neither
total process memory nor export speed. Transform-only motion skips this path.

## Limits and later rejection criteria

Receipts describe reservations. They cannot prove an RSS bound. Packet
sizes, codec delay and scratch, GPU and driver memory, effects, caches,
audio, retained output files and GOP queue overshoot need independent
measurement. A conservative estimate can also starve parallel work. The
one-frame exception can exceed a limit across several concurrent jobs.

Compare enabled and disabled runs on dense motion, stills, crop and resize,
fields, 4K deep video, VP9 alpha, short final groups and delayed encoders.
Record stage peaks, minimum free credits, refusals, fallbacks, wall time
through drain, peak RSS and outstanding capacities after cancellation.
Stress concurrent and nested exports, shrink below live usage, stall mux
and disk, fill the disk, inject encoder failures and cancel mid-flight.
Reject on deadlock, starvation, leaked or double-returned credits, drift
in pictures, packets, audio or group timing, changed error handling, or
over 2% dense-scene wall regression. Reject any memory-bound claim if
attributable peak usage exceeds the credits or grows with timeline length
at fixed limits.
