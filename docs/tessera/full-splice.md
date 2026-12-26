# Independent movie segment spool

## Hypothesis

A high-detail constant-quality MP4 group can exceed the 64 MiB packet budget even though each sample fits. Spooling that group into the cache's private history file should let later exports replay it without retaining the whole group in RAM. Editing a different group should leave it usable. All resource and performance effects are unmeasured.

## Counterexamples

A key picture can reset references while bitrate debt, lookahead or cut choices survive. Two different AVC movies can supply matching halves yet manufacture a cut that a fresh encode omits. Preserve the separate continuous-history policy for rated streams. A cached group may also pass planning and then lose an interior source, including a nested LUT. Recheck the action and source evidence at consumption and keep the evidence from the opened entry through publication. Never replace an already submitted prefix with newly encoded samples.

## Limits

Scope is native, strict export with an encoded cache. Use the existing independent fixed grid and ordered picture closures, including field order and temporal fallback, exact tail, renderer and stream configuration. Keep one private capture lease per cache, the free-space reserve, job quota, record bounds, checksum and normal cache publication. A refused capture drops only cache work. Retain bounded dependency evidence. Use ordinary rendering on a preflight miss and discard the staged movie on a late failure. External encoders, timeline-owned outputs and continuous rate histories are outside the independent spill path.

## Later kill test

Seed multiple groups including one over the memory limit and a short tail. Reopen the cache, edit an interior picture, undo it, switch profile, change the second field and mutate nested footage. Compare decoded frames, sync samples, seek, timestamps and audio against a cold export. Replace a source after an early hit, purge mid-replay, corrupt a later packet, cancel, exhaust quota and force short writes. Reject any stale hit, missing sample, mixed rate history, unbounded retention, visible partial output or change to the previous destination on failure. Measure cold and edited wall time, peak memory and extra disk traffic on identical builds before making a performance claim.
