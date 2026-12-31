# One opening group before export

**HOLD.** Native library experiment at `10wh/all@5c8932061c`. No timing or movie equality result yet. Set `EFFECTCRAFT_PRERENDER=1` and supply a per-output `JobOptions::idle` to opt in. Other values leave the ordinary export path unchanged. The differential example supplies both ends. Desktop FileExporter leaves the option empty. The variable alone cannot accelerate the editor.

## Evidence and scope

- [Factory H](../render-engine-plan/factory/h-precompute-before-button.md) considers keeping a live encoder. [Factory S](../render-engine-plan/factory/s-preview-precompute-deep.md) points out that preview work may already occupy the cache. Start with a single closed group at the known range start, avoiding a second preview cache and cross-edit encoder state. [Earlier product survey](../render-engine-plan/factory/tentacle-precompute.md) distinguishes idle preview caching and export reuse.
- [Salsa backdating](https://salsa-rs.github.io/salsa/plumbing/terminology/backdate.html), [red-green evaluation](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation.html) and [Adapton](https://www.cs.umd.edu/~mwh/papers/hammer13adapton.html) motivate limiting work to likely demand and stopping propagation at equal intermediate results. Here the boundary is the complete ordered group action. Recomputing that action and matching the verified record lets the writer omit downstream drawing and encoding. There is no new per-layer dependency graph.
- At the base, `crates/export/src/speculate.rs:374-493` requires explicit preparation and delivery. [The design](proc-speculate.md) predates the implementation. The existing spool drains and checks packets before sealing, then the reader checks actions and sources again (`kept.rs:169-225,955`, `kept/merkle.rs:21-62`). Keep the current pixel horizon, 64 MiB spool and 120 s expiry. A 60-frame UHD group exceeds the horizon. Fork PR #365 separately explores changing that limit.
- CPU damage (`crates/render/src/cache/damage.rs:240-253`) and GPU allocation identity (`crates/gpu/src/damage.rs:23-84,169`) have their own validity domains. Neither authorizes packet reuse. [Block skip](skip.md) requires live encoder prediction and reconstruction. No codec implements the proposal at `crates/export/src/skip.rs:1-4`.
- Preparation already draws the actual pictures. Separate pre-raster is deferred. `crates/render/src/layers/content.rs:26-50,73-96` binds painting to a source window, scale, cache and sometimes a single-use deferred closure. The private capture at `crates/export/src/speculate.rs:615-636,660-690` has a bounded local cache. A separate pass would need a shared owner and proof of the same sampling context or it could duplicate work.

## Host contract

Keep one IdleExport per intended job. Call tick on an idle worker after two quiet seconds with a fixed snapshot, monotonic Revision and live Conditions. Unknown power and battery refuse work. The existing admission requires external power, at least 512 MiB spare memory and 64 MiB spare disk. Pass the same handoff to ordinary export. Invalidate on preview demand, expiry or intent changes and advance the edit clock on edits and reloads. Drop the owner when the queue item goes away. An unclaimed ticket holds the single spool until invalidated, consumed or dropped.

The foreground takes the ticket once and advances the cancellation generation even on a miss. The worker checks at progress boundaries and before publishing. A running codec call can still delay cancellation. The reader requires the same composition, settings, module, first frame, live revision and existing verified action. No trim remapping through this path. A miss follows normal export. Revision loss during replay can cancel delivery. Audio follows the original job end to end. Never splice AAC. Existing kept caches, hardware, GPU, effects, unsupported rates and sinks remain excluded. Adding a native JobOptions field requires updating exhaustive external literals.

## Model and proof gate

Assume 120 frames, two independent 60-frame groups at 20 ms/frame, 0.6 s other work, 0.1 s replay verification on a hit, 80% hit probability and zero contention or miss cost. At least 3.2 s quiet time covers delay and one group, excluding setup. Cold takes 3.0 s. Expected click time is 3.0 − 0.8 × (1.2 − 0.1) = 2.12 s, **1.42× modelled**. No idle time means no saving. Total work can increase. This is neither a measured median nor a 5× result.

On Mac and AnayPC compare randomized paired cold runs with and without the flag, recording idle work separately, at least 20 pairs per regime. Include no idle, hit, edit, preview interruption, memory pressure, HD and UHD. Compare full bytes, decoded frames, timestamps and audio. Any mismatch kills promotion. Require at least 1.30× median whole-job click speedup in the declared target cohort and no material preview p95 or no-idle regression. Keep off pending real editor telemetry, edit cancellation and hardware proof.

## Cloud check log

Passed on Linux with Rust 1.101.0. The standalone suite covers delay, disabled admission, one-shot consumption, revision mismatch and foreground preemption. It does not compile the writer.

```sh
rustc --edition=2024 --test crates/export/src/speculate/idle.rs -o /tmp/idle-tests && /tmp/idle-tests
# 2 passed
rustfmt --edition 2024 --check --config skip_children=true crates/export/src/speculate/{idle,tests}.rs crates/export/src/speculate.rs crates/export/examples/idle_join.rs crates/export/src/lib.rs crates/host/src/lib.rs
git diff --check
```

Every Cargo command below stopped before compilation at the uncached pinned ecolor dependency. Offline mode preserves the fork-only boundary. No CI result assumed.

```sh
cargo test --offline -p effectcraft-export speculate
export CARGO_NET_OFFLINE=true EFFECTCRAFT_PRERENDER=1
cargo xtask ci --affected
cargo test -p effectcraft-export -p effectcraft-host
cargo clippy -p effectcraft-export -p effectcraft-host --all-targets
cargo test -p effectcraft-export ordinary_export_replays_only_the_unchanged_opening
cargo run -p effectcraft-export --release --example idle_join -- /tmp/effectcraft-opening hevc 2
```

On a provisioned machine repeat the movie test with the flag unset, then run the example for both HEVC and AV1 with fresh directories. The example uses synthetic resource grants and a moving card at 320×180. It requires byte-identical movies including audio and counts actual replayed frames.
