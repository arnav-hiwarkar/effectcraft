# #4301 × 10WH · Decision for Arnav

**Verdict — Move hidden work, memory pressure and preview lag ahead of broader caching.**
Use #4301’s production tests and keep our video export and reuse plan. Build both around one render graph.
Treat the drafts as references. As of 28 December, **0 of 11 PRs had merged**. Neither effort proves a general 10× first export.

## What the measurements support

| Test | Result | What it tells us |
|---|---|---|
| #4303 on Kinahan, two 30-frame sequences on CPU | Every PNG matched. Memory was unchanged. The same build varied by 30% under load. | No reliable speedup. The author withdrew the earlier 21% claim. |
| Kinahan P08, three frames | 44.5–45.2 s with FilmMatch, 2.9–7.8 s without it. Identical PNGs. | A covering layer hid expensive work. Safe skipping on our fork remains unmeasured. |
| Our first exports | Best title export 5.92× with byte-identical PNGs. Demo 1.50–1.55×, memory 3,876 → 1,121 MB. | Results depend on the project. Encoding took 42–68% of demo time. |
| Our repeat export | 36.9× in one test, but 7 of 15 edited cases produced wrong frames. | Keep repeat export reuse on hold. Never multiply this by first-export gains. |

## One proposed system

```mermaid
flowchart TD
  A[Project snapshot and requested quality] --> B[One scheduler and memory budget]
  B --> C[Shared render graph and cache]
  C --> D[Preview, proxies, thumbnails and scopes]
  C --> E[Export at full quality]
  E --> F[Link verified video and encode missing parts]
```

Reuse a result only when its inputs, timing and quality match the request. A draft preview cannot satisfy a full-quality export. If a dependency is unknown, recompute.

## Where we agree and disagree

| #4301 proposal | Our call | Why |
|---|---|---|
| Count work and compare every frame | Agree | Separate repeatable counts from noisy timings. |
| Put all stores under one budget | Agree | A frame cap alone misses plug-in, decoder and GPU memory. |
| Start with a cache of flattened precomps | Disagree with the original order | Kinahan drew 99 of 113 precomps directly into the parent. The author later shifted focus to Classic 3D. |
| Make duplicate requests wait | Adapt | Group identical requests before dispatch so nested jobs cannot block every worker. |
| Rewrite cache keys for speed | Disagree | After #4303, keys took about 3 ms in a 3–6 s frame. Improve keys for correctness. |

## Who covers each area better?

| Area | #4301 | Us (10WH) | Edge |
|---|---|---|---|
| Production rendering | Real 3D timeline and plug-ins | Mostly synthetic export tests | #4301 |
| Hidden layers | Tests a rendered precomp for opacity | Protects required reads, covers fewer layer types | Split |
| Preview | Proposes mid-render cancellation and full quality when idle | Drops queued work but can finish obsolete frames | #4301 |
| Memory | Identifies overlooked stores | Tracks reservations across jobs until release | Split |
| Video delivery | Benchmarks end at PNG | Tests codecs, quality, timing and reuse after edits | Us |

## What they caught that we missed

- A rendered composition can hide a full-frame effect even when its bounds alone prove nothing.
- Moving cameras, depth of field and motion blur can repeat work inside collapsed compositions.
- A single plug-in call can copy a full frame five or more times.

## What we caught that they missed

- A soundtrack edit can reuse the entire verified video stream.
- Matching pictures alone cannot prove that encoded segments will join or play correctly.
- Hardware speed needs a matched-quality comparison on the actual device.

## How our plan changes, in order

1. **Fix measurement first.** Build main and our fork with both stock and patched codecs. Check that counters leave existing optimizations active. Repeat quiet runs across at least 15 scenes.
2. **Add production tests.** Separate camera, projection, blur, plug-in copies, plug-in execution and encoding costs.
3. **Test reuse decisions without changing output.** Replay the failed edits against fresh renders. Any wrong frame blocks rollout.
4. **Bound memory and cancel stale previews.** Include every store. Track peak memory and time to the first changed pixel.
5. **Test hidden layers first on CPU.** Check every pixel of an independent precomp for opacity and preserve required reads. Require at least 10% time savings over the full sequence.
6. **Follow the measured cost.** Optimize Classic 3D or visible plug-ins first if they dominate. Expand caching only where duplicate work remains.
7. **Restart video reuse with audio-only edits.** Require proof of timing and independent playback before joining smaller segments. Keep automatic hardware selection off until calibrated.

[Master plan](MASTER-PLAN-4301.md) · [Issue and results](issue-4301.md) · [December audit](astra1-4301-audit.md)
