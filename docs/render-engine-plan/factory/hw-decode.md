# H09 · Hardware decode qualification cards

**Design only · 10wh/all at 4775587132 · HOLD.** Editors cutting between distant
positions in one UHD movie may pay for the same keyframe prefix repeatedly.
Measure that cost before adding sessions. Keep hardware decode opt-in. No
speed, memory, parity or device claim follows from these cards.

[Master plan S10](../MASTER-PLAN-4301.md) · [R9/C10 gate](../FACTORY-NEXT.md) ·
[Temporal study](t-temporal-decode-deep.md) · [Demand study](f-decode-temporal.md)

## What exists

- [Movie reader](../../../crates/media/src/craft_source.rs) checks software
  history before hardware. A hardware hit calls `note_unrepeatable`. Keep it
  out of persistent reuse and the software seek termination window.
- [Route::frame](../../../crates/media/src/craft_source/hardware.rs) tries
  `EFFECTCRAFT_HW_DECODE` once per route. Preserve its strict AVC/HEVC format
  checks, including regular PTS equal to DTS, geometry and colour. A rejected
  format, unavailable helper, infeasible batch and busy permit can all yield
  `Ok(None)`. That result alone cannot explain the cost or prove software success.
- [Seek windows](../../../crates/media/src/craft_source/hardware/seek.rs)
  hold verified CPU pictures, up to three parked windows beside the active
  one. [Permit](../../../crates/media/src/craft_source/hardware/process.rs)
  allows one live request per process through pipe and reaper release.
  `EFFECTCRAFT_HW_PREFETCH=1` does not create a bank of live device sessions.
- [read_pipe](../../../crates/media/src/craft_source/hardware/output.rs)
  meters actual host reads at debug level, including discarded work.
  Skipping preroll downloads still transfers selected pictures to the host.

## D1 · Account for every demand first

**Media + proof owners.** Extend the existing reader stats and pipe meter in
one opt-in diagnostic change. Join to the worker job by opaque job, source
generation, stream, request and attempt IDs. Include consumer, target tick,
sample ordinal, sync ordinal, actual PTS, requested API and observed provider,
adapter and helper build when known. Never log paths or infer device use from
the request. Leave encoder choice and its forced refusal policy independent.

Record a route decision and a separate terminal delivery. For example, a busy
helper followed by a successful software read produces one demand result.

```json
{"job":7,"source":2,"generation":4,"stream":0,"request":13,"consumer":"export","tick":0,"target":0,"sync":0,"requested":"vaapi","decision":"busy","attempt":null,"delivery":"software","pts":0,"timescale":25,"provider":null,"adapter":null,"helper":null}
```

| Decision | Required action |
|---|---|
| cache, disabled, draft, unsupported | Report bypass separately from a failed launch. Preserve existing cache and draft policy. |
| no_helper, no_plan, busy, input_failed | Keep the original target. Fall through to software unless cancelled. Record the first disabling cause on subsequent bypasses. |
| timeout, bad_output, device_lost | Discard the private batch. Disable the failed route for this source as today. Retry the same demand in software if still live. |
| interrupted_prefetch | Retire stale prediction. A live request may fall back without poisoning later hardware reads. |
| verified_hit, verified_batch | Publish only a verified target for the live generation. Link hits to the original batch. |
| cancelled | Return cancellation. No publication or retry for that request. |

At job drain require demands = cache + hardware + software + cancelled + error,
one terminal row per request. Count speculative attempts separately, including
unused or abandoned ones. Charge compressed bytes, packet feeds, emitted and
downloaded pictures, pipe bytes, elapsed wait, retained bytes and release time
once per attempt. Join hits by batch ID. Unknown counts stay unknown. Reject
missing or duplicate rows, stale generations, fabricated successes and any
unexplained fallback. Inject a busy permit, missing helper, truncated pipe,
wrong ordinal, failed software retry and cancellation during drain. Keep
diagnostics off for timing and reject attribution if tracing shifts wall by >2%.

## D2 · Decide whether a pool pays

**Media + worker owners, after D1.** First compare one ordered source queue
with today's reader. Coalesce only identical source revision, stream, sample,
decode configuration, fidelity, colour and geometry. Share plain and masked
source reads before masking. Keep independent interactive and export cursor
state. Never hold a cache lock across decode, callbacks, waits or Rayon work.
Drop superseded waiters independently. One cancelled viewer must not cancel
an export still consuming the same picture.

Count decoder inputs per delivered output frame separately for ordinary jobs
and offset-heavy jobs. Stop broad expansion at a geometric mean ≤1.3 or if no
ordinary job exceeds 3. If it survives, trial a second cursor only for a
measured recurring offset. Compare against D3 and the existing parked windows
at equal memory. Do not reset at delivery segment boundaries.

Use the worker's shared budget across processes. Reserve foreground progress
before speculation. Charge retained pictures once by allocation, private
decoder references, transient input/output, helpers and device surfaces through
last reader, fence and reaper. A per-process permit alone cannot enforce a
job cap. Deny speculation first on shrink. Keep demand nonblocking on a busy
helper. Test two workers, stalled pipes, a paused writer, source replacement
and late callbacks. Require zero leaks or stale deliveries, ≥1.5× eligible
whole-job speed and peak RSS ≤115% of control for further study. Any confirmed
memory regression still blocks default promotion.

## D3 · Isolate the seek change

**Seek coder on factory/line-hwdec.** Keep #255 software AVC
`EFFECTCRAFT_BOUND_PREROLL` separate from hardware. Run stock, history-only,
#255 alone and the new slice alone, then the combination. Hold helper,
prefetch, source, encoder, budget and cache state fixed within each contrast.
For hardware compare the same supported API with and without the candidate,
plus a software reference. Record which route actually served every request.

Use closed GOP 120 UHD with visible frame ordinals. Alternate runs 80–87 and
320–327, repeat, then jump unexpectedly to 119–121. Add forward, reverse,
hold, dense sequential and end seeks. Force tight bytes and slots. Verify
reference selection at every tick including missing or repeated PTS, reordered
pictures, rotation, open GOP and damaged input. Unsupported hardware cases
must follow the reference software result or error. Compare plane samples,
timestamps, colour, crop and final deterministic bytes. Never insert speculative
frames into the software stop condition. Reject a lost fallback or wrong frame.

Require upper 95% candidate/control wall ratios ≤0.90 alternating and ≤1.02
on each control, beating history alone. Report seek latency separately from
whole export. Stop if gains disappear under actual pressure.

## D4 · Prove one surface handoff before widening

**GPU + media owners, after D1.** Start with one physical Mac and one eligible
8-bit AVC stream. Trace decode output through first GPU sampling. Existing
raw pipes are the download control. A future helper interface must carry an
importable allocation identity, device identity, plane format, offsets, strides,
visible rectangle, range, matrix, sample identity and ready fence. Reject
unknowns, adapter mismatch and incompatible usage before submission. Preserve
the process boundary. Obtain helper and SDK review before adding dependencies.

Retain the producer lease through the last consumer fence, including cancellation.
Quarantine lost-device resources until safe retirement. On failed import use a
verified download or software retry before publication. On uncertain completion
discard unpublished work and fail safely if replay cannot be guaranteed.

Require a correlated physical trace for every claimed frame, same backing
allocation, zero host picture bytes, zero staging or device copies and exact
reference samples in a separate validation run. Include delayed fences,
surface exhaustion, device loss and a forced download that must fail this
classification. Missing counters mean unproven. Qualify encoder import and
other adapters separately. Require ≥10% whole saving and ≤2% dense slowdown
before considering promotion.

## Common decision record

Run the #267 checker controls first. Pin base and candidate, input and binary
digests, flags, driver, adapter, helper, power and cache state. Use at least
five balanced ABBA/BAAB blocks per scene, 20 launches minimum. Measure fresh
launch through publication and exit, including fallback and cleanup. Report
scene results, clustered intervals, peak process-tree RSS and device memory,
output size, parity and declines. Compare shipped defaults separately. Hold
on missing evidence. Disable or revert the isolated slice on wrong output,
silent decline, crash or quality, size or memory regression.
