# Export overhaul · 26 December 2026 · 14:24 UTC

**No eligible merge this hour.** The fork acceptance branch remains `10wh/all` at `394954b1812fbcb63c06ed9d2153716b1a4284bc`. No rebases or force pushes. The development snapshot includes the isolated HEVC single-group retention guard, oversized texture cache guard and opt-in parallel CPU hold reuse. None has an exact-head performance result. The new diagnostic branches remain separate.

## Highest-priority first-export hypothesis

Replay **complete recurring software HEVC constant-QP groups within the first export**. This targets looping motion, where consecutive frames differ and a per-worker last-group cache can miss every recurrence. It would avoid rendering, conversion and search. The workload has to be measured before packet reuse is allowed.

* Independent challenge. At 30 fps and a 30-frame key interval, 24 cycles of A B A C give 96 complete groups but only three unique groups. At equal cost that allows **32× serial work reduction**. Four balanced workers give at most 24× if the first four groups run concurrently. Serializing the three seeds instead caps the improvement at 8× against the parallel control. With no added costs, reaching 10× serial requires at most 7.10% unavoidable elapsed time.
* Builder control. At K=15, 20 cycles of eight groups rotate across four workers. Computing 8 of 160 groups gives a 20× equal-work ceiling and needs at least 94.74% exposed work to reach 10×. If every intervening group is unique in a 48-group alternating sequence, 25 remain and the ceiling falls to 1.92×.
* Kill a match on uncertain subframe state, shutter dependence, changed interior frames, bitrate history, incomplete group, colour, dimensions, renderer or key cadence. Test time-shifted motion, unrelated noise, fractional timing, low memory and the existing last-group cache. An unverified signature never authorizes replay. Report first-export wall through final publication separately from recurrence counts.

No actual loop benchmark or 10× first-export gain is established. The strongest previously measured first-export **oracle** removed HEVC encoding on six old scenes, 10.856× geometric mean and 6.449× worst, run 51940120036. That oracle produced no usable hardware quality comparison.

## Owners and exact heads

Rows identify the fork branch suffix after `10wh/`. Local means the isolated builder checkout had no published branch at the snapshot. A dash means no new result. The ratio column contains actual measurements only on the stated run. GM means geometric mean and worst names the slowest scene or largest regression. Measurements on earlier artifacts appear separately below.

| Lane | Owner | Branch | Exact head | Fork CI | Measured GM and worst | Ceiling or blocker and decision |
|---|---|---|---|---|---|---|
| Acceptance | Lead | [all](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/all) | `394954b1812fbcb63c06ed9d2153716b1a4284bc` | — | — | No new qualifying head |
| Integration | Lead | [system-dev](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/system-dev) | `2a51a6460a81e47cbd253c1c2883c2cebccbd1ca` | — | — | Unbuilt. Direct comparisons pending |
| Loop replay | Loop builder | loop-gop (local) | `2a51a6460a81e47cbd253c1c2883c2cebccbd1ca` | — | — | Top hypothesis. 32× serial model. Count safe recurrences first |
| Motion blur | Shutter builder | [shutter](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/shutter) | `8a4f44f0c1ca69cb52cc3e0adf716c7ce61cebf8` | — | — | Ordinary 2D already reuses its source. 64 identical expensive rasters need 91.43% exposed time. Probe only |
| Static layers | Prefix builder | static-prefix (local) | `2a51a6460a81e47cbd253c1c2883c2cebccbd1ca` | — | — | Park. Zero eligible scenes across 1,080 requested frames. Broader cards model ≤1.70× |
| A1 hints | Oracle builder | [neon-oracle](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/neon-oracle) | `348fb7e6cb37824143943c8e28e70b90a36e31fd` | — | — | Decision-replay lab only. Reject mismatched references or patch. Stop below 1.3× GM |
| A2 splice | Repeat | [neon-splice](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/neon-splice) | `c7f659ead32113d85050740f9dea252edf849de5` | — | — | Reject general 3× edit. Uniform-cost model 1.144× with continuous rate policy. Count misses only |
| A3 tiles | GPU | [neon-tiles](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/neon-tiles) | `e27ec4757efe911db3c4b826703e5d5aae96a9b3` | — | — | Measure only. Moving model needs 29.2% exposed wall for 1.1× |
| B2 preview | Preview builder | neon-preview (local) | `b9ebadebc0b41a2d9d81c5f673cab429e325e48f` | — | — | Reject shared reads. Matching file length and timestamp can admit stale data. Measure overlap against 20% threshold |
| A4 handoff | Hardware | [neon-handoff](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/neon-handoff) | `f6d616db4dd4529eff2d621010b306f8665b960f` | — | — | Measure host stalls. No same-device transfer result or safe shared-surface protocol |
| B4 fanout | Fanout builder | [neon-fanout](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/neon-fanout) | `392babd3ee3da1b94d5eb6111736a3900a6f3e1f` | — | — | Reject concurrent writers. 1.879× distinct-format model. Count eligible duplicate requests |
| B1 precision | Precision builder | [neon-precision](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/neon-precision) | `c0e30d8eb634455b003830da10890edf9c477438` | — | — | 37.32 MB logical traffic per UHD widening. Measure hit and copy frequency |
| B3 decode | Decode builder | [neon-decode](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/neon-decode) | `e163500625a0c8f7ce808cfd00c5afd6dcff747f` | — | — | Trace repeated packet prefixes. Historical free decode and conversion model 1.275× |
| A5 fleet | Fleet builder | neon-fleet (local) | `b9ebadebc0b41a2d9d81c5f673cab429e325e48f` | — | — | Park. Six queue models 1.34–1.52×, independent devices unproven |
| HEVC retention | Repeat | [one-gop-memory](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/one-gop-memory) | `1670ac2fe7a274f6a69a11c42ac7bcf3b0ad8f68` | — | — | 355.96 MiB possible at 1080p, four workers and 15 distinct frames each. RSS unknown |
| Upload cache | GPU | [upload-guard](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/upload-guard) | `63ae8b61c105f43e0ddabdb0fb393e9e932c5799` | — | — | Avoid displacement, may keep more GPU memory live |
| Held pictures | Gates | [rest-carry](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/rest-carry) | `f1b314c33eff25ebc29bb6988838fdc0f473a769` | — | — | Up to 67 of 180 title requests in one scheduling model. Encoder still runs |
| Hardware adapter | Hardware | [vt-unify](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/vt-unify) | `fd6c394afa01379af9b56982bd03c762acf9b461` | — | — | Device and matched quality gates open. Signing and licensing unresolved |
| AV1 host | Transport | [av1-transport](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/av1-transport) | `e3645a92c1ea7fe7a31332d2dde07a51275d9ca7` | — | — | Provider and payload proof missing. Six-scene historical render-only ceiling 4.71× |
| Provider pins | Lead | [codec-pin](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/codec-pin) | `0ce86da3ccf3e110fab1f99215ffeed1ee8fbe1f` | — | — | No exact SVT 4 or Kvazaar executable. No CRF admission |
| Matched census | Gates | [census-match](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/census-match) | `2c9cd8a793e15c0dd25c87a9724341cae48f6525` | — | — | Measure the actual AVC interval before comparing |
| Repeat code | Repeat | [repeat](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/repeat) | `6e7cde2c5a16e20d035e9a38a937b06132a5eab5` | 51949333958 queued | — | Older partial rate policy. Separate red measurement below |
| Repeat harness | Repeat | [bench-repeat](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/bench-repeat) | `486c019cdd8cf24e9835091876913c64e688c9b6` | 51949790830 failed | Unchanged 36.947×, alpha 2.922×. Edit 1.551×, mblur 1.011×. Cold 0.987×, alpha +24.47% | Seven edited scenes held. Candidate 6e7cde2c5 |
| First harness | Gates | [census-integration](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/census-integration) | `dd04a18019b75fea099bdf1ac90ba89c8a2138f3` | 51950120723 failed | 0.960×, fractal +22.40% | 13 mismatched AVC intervals, eight baseline sync failures |
| Dirty candidate | Dirty | [dirty16](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/dirty16) | `7770fe41e628114d00a96961c49a59f18849ba2e` | 51951015959 via bench-dirty16 | 0.977×, alpha +31.96% | Rejected. Compare below. Three Clippy errors, negative control caught injected fault |
| Dirty harness | Dirty | [bench-dirty16](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/bench-dirty16) | `e1e72e572be707196deda7575e6ba7f062af32c6` | 51951015959 failed | — | Broad peak RSS ratio 0.991×, deep +12.81% |
| GPU harness | GPU | [census-gpu](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/census-gpu) | `3dafbbc1cbd95c33a57974b53ad335d4e73e5a3b` | 51951411052 failed | — | Build and stress passed. Four base losses or CPU fallbacks, seven missing sync points, cards regression. No aggregate |
| Still lab | HEVC | [lab-still](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/lab-still) | `ac162893d798cae4b6b753cce1ff2e4da88b5c4b` | 51951978402 failed | Four original scenes 1.120×, demo +0.545% | Encoder-only, title gates missed. No broad result |
| AVC still lab | Still264 | [lab-still264](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/lab-still264) | `849ac4a321b0295c3b8ace83d7eceb1703a9c0f9` | 51950608555 failed | — | Unit failure and cards below gate. No broad result |
| VP9/AV1 lab | StillVPX | [lab-stillvpx](https://github.com/arnav-hiwarkar/effectcraft/tree/10wh/lab-stillvpx) | `44e4c273b60ce50fd19d02ed15d9bb85ef0816cf` | 51950032399 failed | — | Reject default shortcut. 28/48 and 29/48 settings held |

## Acceptance and ETA

No candidate combines green exact-head CI, matched patch and settings, broad improvement and G1–G6 proof. The last job-level snapshot at 14:04 UTC had 54 Ubuntu jobs queued. The run-level snapshot at 14:19 still had repeat and all-main queued. Do not infer a current job count from that earlier sample. No new CI submitted. The next hourly decision is due by 15:24 UTC. A merge ETA is unknown until an eligible same-runner comparison finishes. Rebase downstream work only after a verified advance of all.

[Earlier per-scene first and repeat results](EXPORT-EVIDENCE.md) include all 75 repeat pairs. The current continuous-history policy cannot inherit those timings. In the archived 35 held edits all changed reconstructions fall in the final nominal group. The experiment does not establish a stale cache hit. Preserve the old destination under cancellation or disk failure. No format, licence, dependency or file-deletion change accepted.

## Dirty-region diagnostic · 51951015959

Product `394954b1812fbcb63c06ed9d2153716b1a4284bc` against `7770fe41e628114d00a96961c49a59f18849ba2e`. Artifact 17915294332 SHA-256 `0a46bd522a46d12efa1bd05c61576e9f1f25736f7424ba6d55d8b9dc1e29d7b9`. Ratios are baseline over candidate from the archived summary. Higher is better. All diagnostic rows are retained. The first 15 comprise the broad group. Deep PNG separately reached 1.147× with mattes32 +16.86% elapsed and typing16 +33.36% peak RSS. Deep H.264 reached 1.127× with look16 +0.15% elapsed. Failed independent checks prevent promotion.

| Scene | Wall | Peak RSS ratio | Recorded issues |
|---|---:|---:|---|
| demo | 0.985× | 0.983× | elapsed regression |
| title | 1.001× | 1.004× | — |
| cards | 1.002× | 1.000× | — |
| moving | 1.000× | 1.018× | base independent verification failed |
| grid | 1.002× | 0.983× | base independent verification failed |
| footage | 1.000× | 1.020× | base independent verification failed |
| fractal | 1.000× | 0.996× | base independent verification failed |
| three | 1.001× | 1.002× | base independent verification failed |
| mattes | 0.953× | 1.002× | base independent verification failed, elapsed regression |
| mblur | 1.000× | 1.004× | elapsed regression |
| moving4k | 0.988× | 1.014× | elapsed regression |
| cards4k | 0.999× | 1.014× | base independent verification failed, elapsed regression |
| alpha | 0.758× | 0.930× | elapsed regression |
| deep | 0.999× | 0.886× | elapsed regression |
| odd | 1.000× | 1.014× | base independent verification failed |
| cards16-png | 1.758× | 0.916× | — |
| cards16-h264 | 1.684× | 1.030× | base independent verification failed |
| cards32-png | 1.925× | 0.918× | — |
| cards32-h264 | 1.551× | 0.984× | base independent verification failed |
| title16-png | 1.694× | 1.042× | — |
| title16-h264 | 1.330× | 0.980× | — |
| moving16-png | 0.999× | 0.834× | elapsed regression |
| moving16-h264 | 1.005× | 0.926× | base independent verification failed |
| moving32-png | 0.934× | 0.828× | elapsed regression |
| moving32-h264 | 1.004× | 0.899× | base independent verification failed |
| look16-png | 1.001× | 0.920× | — |
| look16-h264 | 0.998× | 1.034× | base independent verification failed, elapsed regression |
| scattered16-png | 0.999× | 0.924× | elapsed regression |
| scattered16-h264 | 1.002× | 0.947× | base independent verification failed |
| typing16-png | 0.991× | 0.750× | elapsed regression |
| typing16-h264 | 1.057× | 0.783× | base independent verification failed |
| mattes32-png | 0.856× | 1.042× | elapsed regression |
| mattes32-h264 | 1.002× | 0.964× | base independent verification failed |
| comps16-png | 0.999× | 0.935× | elapsed regression |
| comps16-h264 | 1.005× | 1.016× | base independent verification failed |
| cards-png | 1.002× | 1.002× | — |
| cards-h264 | 0.999× | 0.983× | elapsed regression |
