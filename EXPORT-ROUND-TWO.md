# Round two · which export work can disappear?

Source snapshot `79344af7ce6295fed8957489a98117c0146bd7ad`. All decisions concern hypotheses. No acceptance changes. The [earlier measurements](EXPORT-EVIDENCE.md) and [branch register](EXPORT-HOURLY.md) identify actual timed heads. None of the new probes has a performance result.

## Is a virtual MP4 worth building?

**Park for fresh disk movies.** The application already streams each packet by reference to the movie writer, closes the media box and appends the index. It does not relocate the media to put the index first. See crates/export/src/encode.rs lines 1032–1058 and 1150–1155, and the pinned media writer at a754ce6, isobmff/mux/progressive.rs lines 113–138 and 277–283. The in-memory sink consumes the vector in out.rs. Native replacement of an existing destination is different. Backup and in-place write in out/storage.rs preserve destination identity and rollback. Do not remove these safeguards to speed up a new-file benchmark.

Run [51949790830](https://github.com/arnav-hiwarkar/effectcraft/actions/runs/51949790830), attempt 1. The five archived shards cover 15 scenes with five pairs each. Fourteen scenes produced movies. Alpha was a PNG sequence and is inapplicable. The first column uses the original fresh process on a6887eef57. The second uses an unchanged repeat on 6e7cde2c5. Each entry is the median of five per-process write timers divided by that same process’s elapsed time. These are separate workloads. The timer includes more than just muxing and does not isolate all publication work. No extrapolation to large replacements, network filesystems, browser memory sinks or fast-start output.

| Scene | Fresh write share | Repeat write share |
|---|---:|---:|
| demo | 0.1077% | 2.8719% |
| footage | 0.0600% | 1.4122% |
| grid | 0.0372% | 1.2600% |
| moving | 0.0855% | 1.0673% |
| cards | 0.1207% | 0.5993% |
| title | 0.0807% | 0.8371% |
| fractal | 0.0097% | 0.8008% |
| mattes | 0.0298% | 0.8638% |
| mblur | 0.0175% | 0.8748% |
| three | 0.0091% | 0.8746% |
| cards4k | 0.0518% | 0.3900% |
| moving4k | 0.0288% | 0.5558% |
| odd | 0.0860% | 0.8718% |
| deep | 0.0137% | 0.2134% |

Optimistic model for deleting the complete timed stage. For each trial use elapsed / (elapsed − write), take the median per scene, then the unweighted geometric mean. This treats every timed write as critical and assigns zero cost to its replacement. Fixed polling can absorb a saving. The estimates are not A/B speedups.

- Fresh GM 1.000528×, least headroom three 1.000091×, most cards 1.001208×.
- Unchanged GM 1.009751×, least headroom deep 1.002139×, most demo 1.029568×.

## Other decisions

| Proposal | Disposition | Falsifier or next evidence |
|---|---|---|
| Perfect decision hints | Hold. The HEVC lab on 348fb7e6c records exact decisions. | Reject packet, reconstructed state or patch mismatches. Require ≥1.3× representative GM before general hint work. Other codecs remain unmeasured. |
| General expression rewrite engine | Park. Existing targeted stack comparison on another build reached 1.259× over 22 selected cells, worst +1.61%. | Isolate exact repeated pixel work. Include setup. Halt below 1.2× or on any rounding, alpha or colour mismatch. |
| Strongly connected component reuse | Reject cyclic image substitution. Even an inactive return edge can suppress a visible nested source. | Identify repeated acyclic work beyond existing warming. No direct diamond in the 15 recipes. No cycle semantics change. |
| Early playable output | Reject publishing an incomplete or partially upgraded destination. | A fully published shorter preview requires its own requested span and separate filename. Count all flush, seek, AAC sample boundaries and publishing work. |
| Compressed-domain blend | Hold. Coding coefficients alone do not represent displayed samples in a predictive sequence. | Require an actual compatible data path. A moving predictor with zero residual and a different reference is a counterexample to treating residuals as pixels. Reject errors over one code value or BD-rate above +2%, and apply any tighter general gate. |
| Perceptual sparsity | Reject a damage mask as authority to skip coding. | A held caption on moving noise is unchanged yet still needs protection. Require equal-size quality curves, worst text region and chroma. Stop on quality loss. |
| Reprojection | Hold full-frame warp. Existing CPU paths already cache sources and optimize some integer placements. | Count equal local raster inputs before fixed effects and charge the cost of disocclusion and copies. Require ≥1.5×. Never reuse a dithered output as a source. |
| Dyadic refinement | Reject an additive pyramid if final samples still need a full pass. | At constant cost per pixel, a half-width, half-height pass plus a full one costs 1.25 times direct. More spatial levels approach 4/3. Reject total work at or above direct. This model excludes reuse and does not measure latency. |

Any future candidate must preserve complete files and cancellation behavior, independent decode and seek, quality, timing, metadata, geometry, alpha and depth. Use the 15-scene same-runner gate, frame-level adversarial controls, binary and patch receipts, worst elapsed and peak memory. No dependency, format or file-lifetime change is approved here.

## Scope of the three follow-ups

- **Pointwise effects.** The existing targeted stack remains a candidate for an isolated comparison. After that implementation the archived CPU profiles suggest only 1.196× across the 22 selected cells even if both pointwise application and canvas extraction were free. CPU samples overlap and cannot prove whole-export speed. Keep ordered clamps, alpha, working space and per-effect rounding.
- **Nested compositions.** Grid has nine placements over 60 frames. If each of eight later placements copied a full 1920×1080 float RGBA surface every frame, 480 copies would move 15,925,248,000 bytes of payload before requantization. This is conditional arithmetic. Count actual clones and preserve every placement, strict read and warning. Cyclic reuse stays excluded.
- **Reprojection.** Moving an interior window by a single pixel can change padding because alignment depends on its position modulo 64. A matching transform in local coordinates is insufficient. Require the same bounds, alignment, sampling footprint and input. Keep disoccluded areas on the full render path.

The new first-export loop probe is isolated at `d054529776500bdbd8f0443d4710979fd7c657f7`. The preview overlap probe is isolated at `3494356956b19d72d78cd6940c7624940c411c15`. Neither grants cache hits.
