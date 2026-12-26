# One video encode for adjacent queue deliveries

Base `cf5ad25100c06adc6450bff288bc69214e3cf410`. Experimental and off by default.

## Hypothesis

An uncached strict native queue can spend almost a second full encode on a clone of an output module. For adjacent equivalent movies in one immutable item, give the continuous exporter a fresh private packet cache and drain its writer between outputs. A successful follower can replay the leader's complete video history while still mixing audio, muxing and committing to its own path. Measure the whole queue through cleanup. Three copies at most 1.6 times the cost of one is a target. There is no same-queue timing evidence yet. A configured session cache already offers replay and should keep its normal policy.

## Failure case

A tee can make a slow or failing second folder block the first commit. A published movie can change before the next module starts. Even matching every group can splice incompatible rate histories. Two five-frame scene cuts learned in opposite orders can invent a cut in an unchanged ten-frame shot. A preview cache can also accept replaced footage whose length and timestamp stayed the same. Keep destination lifetimes separate, admit only generated inputs and let the strict exporter validate a complete continuous history. Never read back a delivery or borrow preview pixels.

If A fails, B must stay untouched. If B fails, A stays done, B reports its own error, C stays unrun and the next item can run. Stop during B must preserve A and any previous B, leave C unrun and stop later items. Keep the existing queue's progress, post-render, collision and overwrite rules.

## Kill criteria

Reject promotion if no representative pair qualifies, if successful followers still encode video on a claimed hit, or if retention, replay and cleanup erase the savings. Compare single, two and three deliveries with caching disabled and with normal cache policy. Count actual reused frames separately from candidates. Include cold, edited, dense and sparse controls and report wall time, peak memory, bytes and worst regression across five paired trials per scene on the same runner.

Any stale input, altered decode, timing, seek, colour, geometry, depth or audio, unbounded storage, lost error, changed Stop behavior or damage to a prior destination kills the change. Exercise cancellation before entry and during replay, short writes, full storage, aliasing, late replacement, cleanup and crash recovery. A refusal or missing history must allow normal encoding. No speedup or correctness gate is claimed here.

## Opt-in and limits

Set `EFFECTCRAFT_MP4_COPIES=0`, `EFFECTCRAFT_AV1_FANOUT=0` and `EFFECTCRAFT_AV1_LADDER=0` to isolate disk history from automatic staging. Set `EFFECTCRAFT_FANOUT=1` for the native queue. Start with one strict item containing three copies of a generated animation at fresh absolute paths. Use H.264 with a key interval above one, or bitrate-controlled HEVC or AV1 in MP4. Keep the session disk cache and accelerator detached. The normal exporter handles every slot. The engine info log reports the number of reused video frames on successful followers with timing data. Compare it to that output's frame count. A planned match alone proves nothing.

* Compare adjacent unsplit modules by item, composition, render settings and the entire output module except its destination template. Require different resolved names, errors-only logging, no skip, no quota provider and no overflow folders. Probe for an absent leaf only as each slot starts. A prior file, symlink or inconclusive probe gets the normal writer without private history. Publication and late-arrival protections always remain with that writer.
* Only projects made of generated layers qualify. Even unused footage, proxies, text, effects and enabled expressions exclude the snapshot. External audio footage therefore takes the ordinary path too. Audio settings must match and each mux still runs the normal audio code. The host independently declines packet reuse for sinks and hardware-managed streams.
* The cache lives in a fresh temporary directory for one consecutive run. Require reported space for a 256 MiB cache above the normal disk reserve and reject detected memory-backed storage. The exporter can retain up to 64 MiB of video payload, for 2 through 65,536 frames here. A rejected or unreadable history falls back to encoding. Drain asynchronous writes after each export. Discard the cache on an error, a redirect, a missing receipt, a follower miss or the end of the run. The queue never copies a published movie.
* The free-space probe and cache drain are synchronous and can delay Stop on slow storage. Space can change after admission. Ordinary scope exit removes the temporary directory on a best-effort basis. A crash or failed removal can leave private scratch files. A later run never opens that directory for reuse.
