# Export evidence and development branches

Fork-only review, 26 December 2026 at 14:06 UTC. The integrated source snapshot is `5ab5fd0dd`. It has no build, correctness, speed or memory result. The following numbers identify earlier binaries and have different eligibility conditions.

## First export

[Diagnostic run 51950120723](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51950120723) compared `394954b181` with `a6887eef57`. Five trials per side for each of 15 scenes. Each ratio divides the baseline median by the candidate median. Higher is better for both columns. Peak RSS is reported in MiB.

**Hold all 15.** The elapsed ratio has a geometric mean of 0.9600×. Fractal regressed 22.40%. The RSS ratio has a geometric mean of 0.9848×. Demo used 15.93% more memory. Fourteen outputs changed bytes. The comparison does not isolate the proposed optimizations.

| Scene | Base s | Candidate s | Speed | Base MiB | Candidate MiB | RSS ratio | Baseline sync check |
|---|---:|---:|---:|---:|---:|---:|---|
| demo | 8.196 | 8.488 | 0.966× | 954.6 | 1106.7 | 0.863× | No recorded error |
| title | 2.028 | 2.223 | 0.912× | 227.4 | 222.7 | 1.021× | No recorded error |
| cards | 1.232 | 1.331 | 0.925× | 268.1 | 285.0 | 0.941× | No recorded error |
| moving | 2.469 | 2.467 | 1.001× | 847.1 | 848.3 | 0.999× | Missing sync frame |
| grid | 5.592 | 5.876 | 0.952× | 1295.3 | 1347.3 | 0.961× | Missing sync frame |
| footage | 3.992 | 4.198 | 0.951× | 1035.7 | 965.1 | 1.073× | Missing sync frame |
| fractal | 10.169 | 12.446 | 0.817× | 994.9 | 910.4 | 1.093× | Missing sync frame |
| three | 12.688 | 14.244 | 0.891× | 995.7 | 1003.1 | 0.993× | Missing sync frame |
| mattes | 4.357 | 4.846 | 0.899× | 1038.4 | 950.9 | 1.092× | Missing sync frame |
| mblur | 6.770 | 7.670 | 0.883× | 937.0 | 1017.0 | 0.921× | No recorded error |
| moving4k | 4.840 | 4.827 | 1.003× | 2327.6 | 2288.2 | 1.017× | No recorded error |
| cards4k | 2.055 | 2.256 | 0.911× | 824.1 | 888.5 | 0.927× | Missing sync frame |
| alpha | 0.313 | 0.314 | 0.998× | 110.6 | 112.0 | 0.988× | Sequence |
| deep | 5.179 | 3.456 | 1.499× | 798.6 | 799.1 | 0.999× | No recorded error |
| odd | 2.755 | 2.960 | 0.931× | 745.2 | 813.5 | 0.916× | Missing sync frame |

The original H.264 encoder hardcoded a two-second keyframe interval, 60 frames here. The newer encoder honored the requested 10, 20 or 30 frames. All 13 AVC pairs therefore used different maximum intervals. Eight short baseline files failed the independent sync-frame requirement. The stored errors do not distinguish the absence of an initial sync sample from the absence of a later seek point. Do not infer a codec defect from that message alone. The next comparison must match effective settings and preserve seek checks.

Source archive `17915158954` from attempt 1, SHA-256 `ad2ca720a0d10e687e523025ca3af11af90fcae506d317cc1e364da8afcaba90`.

## Repeat and revision

[Repeat run 51949790830](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51949790830) uses `a6887eef57` and `6e7cde2c5`. All 15 scenes have five pairs each. The summary job failed. Both builds and the formats shard passed. The other four shards flagged changed reconstructions. Each ratio is the median of five elapsed or peak RSS ratios. Cold and unchanged compare the old baseline with a cache fill or hit. Edit compares the fresh revision with a cached revision. The geometric means include all seven held scenes.

**Unchanged 36.947×, edit 1.551×, cold 0.987×.** Six scenes reached 50× unchanged. Alpha was the slowest repeat at 2.922× and regressed 24.47% on cold export. Motion blur was the slowest revision at 1.011×. With caching off the candidate ran at 0.998× overall, worst title +3.60%. RSS ratios were 21.359× unchanged, 1.069× edited and 0.988× cold. Worst RSS changes were alpha 4.106× better unchanged, title +2.38% edited and alpha +13.15% cold.

| Scene | Cold | Base ms | Repeat ms | Repeat speed | Repeat RSS ratio | Edit speed | Edit RSS ratio | Changed frames per trial |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| demo | 1.001× | 8052.82 | 110.82 | 72.663× | 28.876× | 3.918× | 1.075× | 0 |
| title | 0.965× | 2721.88 | 109.34 | 24.962× | 6.308× | 2.312× | 0.977× | 0 |
| cards | 1.000× | 1626.28 | 115.00 | 14.159× | 7.786× | 1.326× | 1.009× | 0 |
| moving | 1.001× | 3049.14 | 111.67 | 27.276× | 23.300× | 1.485× | 1.007× | 0 |
| grid | 1.013× | 8361.16 | 111.09 | 75.264× | 39.858× | 1.424× | 0.994× | 20 |
| footage | 0.975× | 3963.16 | 107.06 | 37.121× | 25.855× | 1.438× | 1.288× | 20 |
| fractal | 1.000× | 15667.46 | 109.79 | 142.809× | 27.286× | 1.510× | 1.055× | 10 |
| three | 1.006× | 18054.68 | 112.01 | 161.190× | 30.753× | 1.499× | 1.000× | 10 |
| mattes | 1.038× | 5765.72 | 110.78 | 52.124× | 30.264× | 1.469× | 1.031× | 10 |
| mblur | 1.002× | 9489.54 | 113.08 | 83.839× | 28.480× | 1.011× | 0.987× | 0 |
| moving4k | 0.995× | 4558.06 | 109.84 | 41.493× | 63.868× | 1.453× | 1.255× | 10 |
| cards4k | 1.001× | 2035.67 | 112.79 | 18.048× | 23.968× | 1.244× | 1.026× | 10 |
| alpha | 0.803× | 311.36 | 106.56 | 2.922× | 4.106× | 1.492× | 1.100× | 0 |
| deep | 1.029× | 3336.01 | 109.75 | 30.396× | 24.516× | 1.494× | 1.270× | 0 |
| odd | 0.999× | 2742.41 | 109.97 | 24.920× | 23.140× | 1.467× | 1.028× | 0 |

All 75 unchanged outputs matched their baseline and cold file digests and reused every frame. Footage audio-only speed was 37.729×. Seven scenes had different decoded frames on all five revisions. These require quality review. The 100 ms completion polling interval was still present. External unchanged medians were 106.56 to 115.00 ms, including startup and cache work.

The newer development host requires one continuous rate history for rated streams. Edited rated movies can therefore miss entirely. Neither the old edit speed nor the old quality discrepancy should be attributed to the new host. Measure this policy independently.

Run 51949790830, attempt 1. Harness `486c019cdd8cf24e9835091876913c64e688c9b6`. SHA-256 digests of the retrieved fork artifacts follow.

| Archive | SHA-256 |
|---|---|
| 17914927156 | `e247593e8ffed7e23dcb352afae7cdf20827fc51e8ca5965187dcfd3d20677ec` |
| 17915386933 | `53fc4ea1990a42ecf9ce37f2ca8ca47aa1299447f31ba5779134cdba0a306f78` |
| 17915284408 | `752aaab1c4d4ff95a7a0083279813ae784a972fe5db4370ff9ee33d40ab241c0` |
| 17916135596 | `64b39741d7c4b493c27646015c1b7bbfa27b716fcffcba8a23803c4b18f3ceb6` |
| 17915298652 | `89a7f7654117eae1ef24d3ec97c0672c8a08c368358da892657470a30ec35c24` |
| 17915709597 | `227ae31cdd7be5c57b2139729a56e216af18ccc48cc2f7a3032a0e866897052d` |

## Lane register

Heads below refer to the isolated source branches on the fork. An earlier lab or wrapper run supplies evidence only for its own inputs. Every newly listed port, correction and integration is unbuilt.

| Area | Branch and head | Evidence and disposition |
|---|---|---|
| Integration | 10wh/system-dev 5ab5fd0dd | Source only. 10wh/all remains 394954b181. |
| HEVC still | 10wh/hevc-report 0d7c824e9 | 51951978402 threshold failed. Four original scenes 1.120× encoder GM, worst +0.545% elapsed. |
| H.264 still | 10wh/still264-follow 32d73a6d8 | 51950608555 unit failed. 60 matched pairs on combined experiment. Cards missed 1.3×. |
| VP9 and AV1 still | 10wh/stillvpx-follow 3b7971035 | 51950032399 failed. 28/48 and 29/48 settings rejected for two alternatives. Full search restored as default. |
| Repeat | 10wh/repeat 6e7cde2c5 | 51949333958 queued at snapshot. Benchmark 51949790830 failed on revision holds. |
| Segment storage | 10wh/history-spill 207c67b6d and 10wh/history-replay 68afa1879 | Integrated native opt-in. One bounded file handle and two validation passes. Unix space query needed for capture. |
| Hardware | 10wh/vt-unify fd6c394af | Integrated opt-in. 51949276838 passed on the older hardware wrapper only. Matched-quality study, licensing, signing and real device tests open. |
| Alternative AV1 | 10wh/av1-transport e3645a92c | Host transport only. Missing provider and payload validation. No external codec supplied or run. |
| Evidence | 10wh/repair-gates 08fef9ffe and 10wh/corpus-report b37afe02c | 51950167744 and 51950120723 failed on earlier revisions. Repairs isolated. |
| Drawing | 10wh/draw-port 24051ad73 | Integrated shadow port. 51942086654 succeeded on earlier drawing lane, 51942076374 overall red. Lit 3D alone cannot establish broad speed. |
| Conversion | 10wh/deep-sink aa3431e17 and 10wh/sparse-convert 98aad6fc2 | Integrated Main10 plane sharing and aligned partial 8-bit conversion. |
| Dirty regions | 10wh/fuse-prior 8bd9bd27f | Integrated optional consecutive row-pair reuse. 51951015959 covers another candidate. |
| GPU | 10wh/packed-flight 4b6e38383 and 10wh/gpu-fleet a2a3288b7 | First opt-in integrated. Separate external fleet includes experimental surface formats. 51951729461 covers verifier controls only. |
| Lookahead | 10wh/flight-budget 1925ef215 | Integrated shared queue watermark, opt-in. One speculative pass can cross the watermark. |
| Stack and tails | 10wh/stack 689016fb9 and 10wh/tails-follow 8c7c9e519 | 51951085792 stack wrapper passed. 51951192428 failed engine Clippy. Isolated source correction unverified. |

No production promotion. G1–G6 remain open. Recheck exact build identity, decode and seeks, rate and quality, format and colour fidelity, failure safety, full corpus coverage and peak memory before a performance claim.

## Fork queue and launch order

The 14:04 UTC snapshot of the 100 most recent fork workflows identified 13 active runs. Their job listings contained 54 waiting jobs and 18 in progress. All 54 waiting jobs requested Ubuntu 24.04. Seven were lint jobs and 47 were test shards. The constraint here is full gate fan-out. The snapshot cannot identify a provider-wide capacity limit.

| Waiting jobs | Fork run IDs | Position |
|---:|---|---|
| 49 | 51949858538, 51949333958, 51949138347, 51948391560, 51948186473, 51945206266, 51944628913 | Seven gates each waiting for lint and all six tests |
| 5 | 51944136693 | Tests 2 through 6 waiting |

For 51949333958 the two initial changes jobs waited 44m10s and 45m28s to start. Gate selection waited another 20m04s. For 51944016927 the elapsed time from creation of the changes jobs to start of the last test was 2h06m01s. These are scheduling observations, not compile times. The repeat benchmark summary became available after this snapshot.

While more than 20 jobs are waiting, keep new heavy submissions at zero. Consolidate compatible source work for measurement, retain the independent branches and gate each proposed landing at its actual head. Do not cancel existing jobs, drop a shard or credit a result across heads. Next benchmark priority is an equal-settings baseline using the isolated 10wh/census-match correction at 2c9cd8a79. No CI throughput gain has been established.
