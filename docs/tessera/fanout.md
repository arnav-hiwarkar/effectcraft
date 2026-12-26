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
