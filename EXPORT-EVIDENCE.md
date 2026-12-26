# Export evidence and development branches

Fork-only review, 26 December 2026 at 13:55 UTC. The integrated source snapshot is `5ab5fd0dd`. It has no build, correctness, speed or memory result. The following numbers identify earlier binaries and have different eligibility conditions.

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

[Repeat run 51949790830](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51949790830) uses `a6887eef57` and `6e7cde2c5`. Only the demo and simple shards were available at the snapshot. All six scenes have five pairs. Each speed is the median of paired elapsed ratios. Unchanged compares base with repeat. Edit compares a fresh revision with a cached revision. RSS compares base with unchanged repeat. Intervals below are external process times. No overall score while nine scenes are missing.

| Scene | Base ms | Repeat ms | Repeat speed | Repeat RSS ratio | Reused / total | Edit speed | Edit frames differing from fresh per trial |
|---|---:|---:|---:|---:|---:|---:|---:|
| demo | 8052.82 | 110.82 | 72.663× | 28.876× | 300 / 300 | 3.918× | 0 |
| footage | 3963.16 | 107.06 | 37.121× | 25.855× | 60 / 60 | 1.438× | 20 |
| grid | 8361.16 | 111.09 | 75.264× | 39.858× | 60 / 60 | 1.424× | 20 |
| moving | 3049.14 | 111.67 | 27.276× | 23.300× | 60 / 60 | 1.485× | 0 |
| cards | 1626.28 | 115.00 | 14.159× | 7.786× | 90 / 90 | 1.326× | 0 |
| title | 2721.88 | 109.34 | 24.962× | 6.308× | 180 / 180 | 2.312× | 0 |

All 30 unchanged pairs matched the baseline file digest. Footage audio-only speed was 37.729×. The grid and footage picture edits differed from fresh encodes by 20 decoded frames in each of five trials. Both remain held for quality review. The 100 ms completion polling interval was still present. Inside-export repeat medians ranged from 7.1 to 43.1 ms. External process medians ranged from 107.06 to 115.00 ms. The gap also includes startup and cache work.

The newer development host requires one continuous rate history for rated streams. Edited rated movies can therefore miss entirely. Neither the old edit speed nor the old quality discrepancy should be attributed to the new host. Measure this policy independently.

Source archives `17914927156` and `17915386933`, attempt 1. Their SHA-256 digests are `e247593e8ffed7e23dcb352afae7cdf20827fc51e8ca5965187dcfd3d20677ec` and `53fc4ea1990a42ecf9ce37f2ca8ca47aa1299447f31ba5779134cdba0a306f78`.

## Lane register

Heads below refer to the isolated source branches on the fork. An earlier lab or wrapper run supplies evidence only for its own inputs. Every newly listed port, correction and integration is unbuilt.

| Area | Branch and head | Evidence and disposition |
|---|---|---|
| Integration | 10wh/system-dev 5ab5fd0dd | Source only. 10wh/all remains 394954b181. |
| HEVC still | 10wh/hevc-report 0d7c824e9 | 51951978402 threshold failed. Four original scenes 1.120× encoder GM, worst +0.545% elapsed. |
| H.264 still | 10wh/still264-follow 32d73a6d8 | 51950608555 unit failed. 60 matched pairs on combined experiment. Cards missed 1.3×. |
| VP9 and AV1 still | 10wh/stillvpx-follow 3b7971035 | 51950032399 failed. 28/48 and 29/48 settings rejected for two alternatives. Full search restored as default. |
| Repeat | 10wh/repeat 6e7cde2c5 | 51949333958 queued. Earlier partial-policy results above. |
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
