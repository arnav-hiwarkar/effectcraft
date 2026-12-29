# Factory-next decision and delivery plan

**30 December 2026 · 00:09 IST checkpoint · fork only · 39 merged · HOLD release and performance claims**

[Ledger](#ledger-summary) · [Merged PRs](#39-merged-prs) · [Open work](#open-work) · [Release checklist](#release-checklist) · [Decisions](#decisions-for-maintainers)

Luna can continue internal qualification of [`arnav-hiwarkar/effectcraft` at `6be2a8f4d`](https://github.com/arnav-hiwarkar/effectcraft/commit/6be2a8f4d897506697241bc5e5878d3c0d35d9f3). **First fix the checker that can pass broken picture comparisons, then verify forced hardware refusal and safe file replacement.** A faster run that drops an effect, silently changes encoder or damages the previous movie fails the gate. Keep experimental switches off and shadow results advisory. Hosted CI stays off. Luna is the sole merger on `10wh/all`.

There is no integrated build verdict or qualifying whole-job result for these 39 merges. The Z2 report covers only the first 13 at `c7144ca19`. It records formatting and whitespace passes and a six-package check blocked by incompatible Rust metadata pending a consistent-toolchain retry. Cargo lock timeouts, direct Rust harnesses and clean trial merges leave the corresponding crate checks open. At the **30 December 05:05 IST** checkpoint Luna should report the actual head, count, default exposure, failures and outstanding owners, even if the verdict remains HOLD.

## Ledger summary

The work began at `9eacb786c` on the fork’s `10wh/all` branch. The first six checkpoints come from the working ledger. The final row extends it using first-parent history. Times are IST.

| Checkpoint | Merged | Head | Progress |
|---|---:|---|---|
| Dec 29 23:12 | 3 | `127f8c7fc` | Damage deduplication, zero matte and prefetch landed. |
| 23:16 | 13 | `c7144ca19` | The integrated check covered this snapshot only. |
| 23:20 | 14 | `be1415364` | Device access and licensing remained open. |
| 23:32 | 20 | `3efb5d7ca` | Four repairs and hardware refusal checks remained open. |
| 23:48 | 29 | `dac6022bb` | Six repairs and three verification tasks remained open. |
| 23:56 | 33 | `bef6d9615` | Build contention limited verification. |
| Dec 30 00:09 | 39 | `6be2a8f4d` | Added #264, #223, #234, #259, #230 and #237 in order. |

## Coverage matrix

Each owner is responsible for returning the named evidence. Lane codes identify the work in the findings and reviews. New assignments below are proposed handoffs. Luna holds any unassigned work until accepted. All eight outcomes remain unqualified on this head.

| Goal and user wait | What landed | Blocker and accountable owner | Next decision |
|---|---|---|---|
| **5× cold** · launch to published output and exit | #222, #235, #238, #246, #257, #223 and #264 CPU trials. #225, #244, #254 and #230 count opportunities. #251 removes a clone by default. | **Y6** has four false passes in the picture checker. **X1** lacks quiet, pinned stock pairs and representative job timings. | Reject six corrupted inputs and pass the clean one. Retest hidden and pre-echo with exposed and pre-blur controls, then demo, moving, 4K and ProRes. Require lower 95% bound ≥5× on the declared population. X1 · Y6 |
| **GPU rendering** · same movie and encoder | #231 staging, #232 temporal sharing, #240 placement counters, #248 Classic overlap, #249 LUT rounding, #259 direct blur sampling. | **X2/X6** lack physical traces of auxiliary work, transfer costs and fallbacks. **Mac operator** owns Mac handoff and **the project lead** owns device access. | Require 100% of picture operations accounted for on device, zero CPU picture work and zero unknowns for “full GPU”. Qualify decode and encoder import separately. A route win needs ≥10% whole saving and ≤2% dense slowdown. X2 · Y3 |
| **Hardware encoding** · matched output intent through close | #239 tightens explicit CLI Hardware. #250 audits calibration gaps. #258 bounds helper launches and #261 filters legacy Auto rows on request. | **C2/X7** need #243 and cross-entry tests. **X3/R3** lack verified sessions, equal-quality comparisons and live calibration on each device. | Hardware must prove physical use or refuse. Software must bypass hardware. Only Auto may fall back before submission with a reason. No new Auto row until ≥1.5× whole over qualified software and ≤10% losing choices. X3 · Y4 |
| **Exporter** · button through last delivered output | #255 bounded AVC preroll, #247/#262 audio boundary checks in AVC shadow replay, #263 PNG retention guard. | **X4** lacks joined stage times and independent format checks. **D5** lacks cancellation and overwrite proof. **L1** owns the six historic Main10 differences. | Account for ≥98% of wall time without adding overlapping clocks. Verify all frames, PCM, timestamps, seeks, metadata and replacement. One partial success or lost destination blocks release. X4 · D5 |
| **Precompute** · last edit to playable file | #242 limits lookahead after >30% unused frames and #260 after >20% unused packet bytes. Both guards off. | **C3/E4** have no ordinary editor caller or measured benefit. **R1** needs actual prediction histories and proof that a paused session resumes exactly. | Compare against passive and unlimited prediction including abandoned work. Require ≥70% useful speculative CPU, ≤20% wasted writes, ≤3% preview penalty and interruption p95 ≤50 ms. Packet bytes alone cannot measure disk waste. C3 · R1 |
| **Repeat and revisions** · click, last edit and seed-inclusive session | #226 sparse disk carry, #228 nested histories, #229/#254 PNG diagnostics, #247/#262 replay diagnostics, #237 sealed AVC track trial. | **Luna** must confirm the missing D2 identity handoff. **B17/D5** need independent references for seven historic divergences, #237 and #252. | Keep new reuse in shadow until zero false hits and 100% dirty recall. For ≥20 projects require ≥10% session savings, ≥2× revision geometric mean and worst ≥0.95×. D3 · C4 |
| **Preview** · input to first correct visible pixel and exact settle | #221 dirty spans, #224/#236 prefetch, #233 timeline probes, #241 hidden panes, #234 foreground reserve. | **D4/C5** lack visible-frame and camera-switch proof. **B9/D6** need #234/#253 under paused export, pressure and cancellation. | For ≥1,000 scheduled inputs per group require p95 ≤0.80× control, export wall ≤1.02×, zero stale frames, lost replacements, stalls or new audio underruns. D1 · D4 |
| **Memory** · simultaneous peak through drain | #251 CPU allocation, #232/#246 work lifetime, #258 helper cap, #263 idle PNG scratch. | **C6** must resolve #245 packet changes. **Y1/E5** lack simultaneous host, helper, device and spill measurements. **D3 allocation lane** owns #256. | Compare cold and warm, constrained and normal budgets, RGB and RGBA. For #263 require observed refusals, ≥10% lower pressured RSS and ≤2% wall cost. Half-memory needs peak ≤0.50× on the stated scope with no displaced cost. Y1 · #263 review |

## What the numbers establish

| Evidence | Result | Limit on interpretation |
|---|---|---|
| **Measured, historical** · Y2, run 51870425145 | Eight scenes × three formats × three repeats. Summed process waits **852.56 → 303.54 s (2.81×)**. PNG 3.19×, AVC 2.84×, ProRes 2.53×. Only 10/72 pairs reached 5×, all grid or title. Grid AVC and ProRes RSS rose. | Moving refs, patched fast arm, fixed order, unknown cold stores and incomplete hashes. These figures describe an earlier screen. They cannot establish current speed or parity. |
| **Measured, historical** · Y6, r0054 | Only 2/18 contrasts cleared the retrospective screen. Four-frame AVC median was 6.089× hidden and 6.632× pre-echo. Six-frame demo and footage slowed to 0.789× and 0.660×. Moving HEVC differed in 36/36 frame comparisons. | Generated CPU windows without sound or accelerator. Preserve failures, withhold aggregate and diagnose differences. A digest difference alone cannot rank quality. |
| **Measured, isolated** · [#221](https://github.com/arnav-hiwarkar/effectcraft/pull/221), [#251](https://github.com/arnav-hiwarkar/effectcraft/pull/251), base `9eacb786c` | Aligned nested dirty-span debug p95 **1,062.616 → 1.975 ms**. A single UHD Set Channels call with a stretched small source reduced median process peak **406,028 → 276,774 KiB** (31.83%). Full-size source rose 0.04% within overlapping ranges. | Both changes run by default when eligible. B1 must check staggered edits and carried pixels. B5 must count real CPU dispatches, GPU/cache bypasses and export peaks. Neither result measures whole user wait. |
| **Measured, historical and derived** · R1 | Five trials of one software AVC sound revision totalled 20.331310 → 0.535161 s (37.99×). Including seed gives 1.935× by arithmetic. | Different binaries and intervening edits. The fast revision used existing replay. Exclude this from cold and from credit for new donor code. |
| **Source audit and proxy measurements** · Y3, Y4 | 271 of 284 picture-capable built-ins have GPU entry points at the audit pin. Of 308 total, 24 are controls, data or audio. Archived virtual-Mac HEVC moving lost 1.08/0.85 dB U/V against a nearby stock sample and ≥2.32 dB at frame zero on the proxy. | Catalogue counts cannot show runtime residency. One archived rate and a reconstructed reference cannot clear a physical device or establish a rate curve. |
| **Modelled only** · Y2, X3 | The historical 5× budget was 170.512 s, leaving 133.028 s to remove. Free AVC still leaves 197.32 s. Demo and moving jobs account for 75.4% of the gap. An experimental joint NVENC path can launch ten sessions and submit 150 probe pictures before frame zero. | Rank shared render work, ProRes and probe cost ahead of deeper queues. Measure actual overlap. Never multiply isolated ratios or treat a possible launch count as elapsed time. |

For a baseline wait **B**, fixed work **F** and **N** frames, a 5× result leaves at most **(B/5 − F)/N** per frame. Stop a standalone proposal when even removing all its work cannot fit that budget. The historical 300-frame AVC demo illustrates the sensitivity. A 3.018 s budget fits a modelled 2.760 s continuous pipeline but misses at 3.204 s with four-frame restarts. X1 must measure actual empty intervals before changing the scheduler.

## 39 merged PRs

Verified the [ledger](#ledger-summary) range `9eacb786c508e9b3e8b828af77b6418f0f0e0db5..6be2a8f4d897506697241bc5e5878d3c0d35d9f3` against the fork. The last merge was #237 at 18:39:18 UTC on 29 December. Each row pairs the second parent with its first-parent merge commit. **39 distinct PRs, zero unmatched commits**. #224 and #236 are separate changes in one lane. The list is ordered by integration.

```sh
gh pr list -R arnav-hiwarkar/effectcraft --base 10wh/all --state all --limit 100 \
  --json number,title,state,mergeCommit,mergedAt,headRefName
gh api repos/arnav-hiwarkar/effectcraft/branches/10wh%2Fall --jq .commit.sha
gh api 'repos/arnav-hiwarkar/effectcraft/pulls?state=all&base=10wh%2Fall&per_page=100' \
  --jq '.[] | [.number,.head.sha,.merge_commit_sha,.merged_at,.draft] | @tsv'
git log --first-parent --reverse --format='%H %P %s' 9eacb786c..6be2a8f4d
```

**Exposure by primary change** · 2 default, 1 explicit CLI selection, 25 default-off trials, 9 diagnostics and 2 tests. “Off” refers to the experimental behavior. Exercise shared paths with switches unset too, especially #224's lazy scan and #260's settlement accounting. Unless identified above, whole-job impact is **unmeasured**. The PR links point to the fork. Lane codes refer to internal findings and reviews.

| Fork PR | PR tip → merge | Owner | Exposure | Change |
|---|---|---|---|---|
| [#221](https://github.com/arnav-hiwarkar/effectcraft/pull/221) | `9247754a8` → `14ee95647` | B1 | Default | Deduplicate identical damage spans on return from nested compositions |
| [#222](https://github.com/arnav-hiwarkar/effectcraft/pull/222) | `79d5a8744` → `dcc0c9d9f` | B6 | Off | Skip exact-zero mattes before bounded Classic CPU shading |
| [#224](https://github.com/arnav-hiwarkar/effectcraft/pull/224) | `13ab43499` → `127f8c7fc` | B4 | Off | Charge prefetch slots only for new jobs |
| [#225](https://github.com/arnav-hiwarkar/effectcraft/pull/225) | `994a3e728` → `80f3be33e` | B18 | Diagnostic | Count hidden layers and footage probe outcomes |
| [#226](https://github.com/arnav-hiwarkar/effectcraft/pull/226) | `a6a3968b4` → `9e5eaf3ef` | B15 | Off | Skip absent disk donors during edit carry |
| [#227](https://github.com/arnav-hiwarkar/effectcraft/pull/227) | `927443b7f` → `f9a64a3c5` | B13 | Test | Replay sparse backdrop demand through Classic 3D |
| [#228](https://github.com/arnav-hiwarkar/effectcraft/pull/228) | `2c7e2dbf2` → `2a32ded50` | B17 | Test | Exercise 512 nested undo and restart histories |
| [#229](https://github.com/arnav-hiwarkar/effectcraft/pull/229) | `505398087` → `b467ca97a` | B10 | Diagnostic | Compare static child predictions with decoded PNGs |
| [#231](https://github.com/arnav-hiwarkar/effectcraft/pull/231) | `431e46bf8` → `dd8d4769a` | B12 | Off | Preflight Compound Blur and count staging reservations |
| [#232](https://github.com/arnav-hiwarkar/effectcraft/pull/232) | `ec0f1bf1f` → `833653606` | B11 | Off | Share Timewarp endpoints and crops inside one shutter |
| [#233](https://github.com/arnav-hiwarkar/effectcraft/pull/233) | `ca94e4958` → `2848c5a5b` | B2 | Off | Skip layer-only timeline probes and batch disk lookups |
| [#235](https://github.com/arnav-hiwarkar/effectcraft/pull/235) | `455dfa598` → `1fa389570` | B8 | Off | Retry exact channel tables after dense edges |
| [#236](https://github.com/arnav-hiwarkar/effectcraft/pull/236) | `2c49f49d3` → `c7144ca19` | B4 | Off | Stop duplicate prefetch joins on short loops after #224 |
| [#238](https://github.com/arnav-hiwarkar/effectcraft/pull/238) | `ca855c32d` → `be1415364` | X8 | Off | Accumulate Basic Soft Linear noise by CPU row |
| [#239](https://github.com/arnav-hiwarkar/effectcraft/pull/239) | `32ae6ae62` → `02fccea1e` | X7 | Explicit | Require session confirmation for CLI Hardware and add optional fallback tracing |
| [#240](https://github.com/arnav-hiwarkar/effectcraft/pull/240) | `d536a1917` → `f31f5bb04` | X6 | Diagnostic | Count GPU effect residency and canvas crossings |
| [#242](https://github.com/arnav-hiwarkar/effectcraft/pull/242) | `74d92d3ca` → `20f2c26ba` | C3 | Off | Limit idle prediction after unused frames |
| [#241](https://github.com/arnav-hiwarkar/effectcraft/pull/241) | `41ffdae9c` → `1d92a34b1` | C5 | Off | Prune queued previews for hidden side panes |
| [#244](https://github.com/arnav-hiwarkar/effectcraft/pull/244) | `ea7247a7d` → `0611a9df2` | C7 | Diagnostic | Count repeated native Wasm guest work |
| [#246](https://github.com/arnav-hiwarkar/effectcraft/pull/246) | `bcc4edddd` → `3efb5d7ca` | C8 | Off | Delay large styled text samples until needed |
| [#247](https://github.com/arnav-hiwarkar/effectcraft/pull/247) | `01708f34f` → `e3547378e` | C4 | Diagnostic | Trace AVC replay segments and audio mix boundaries |
| [#254](https://github.com/arnav-hiwarkar/effectcraft/pull/254) | `aa5296aad` → `3bc054883` | D8 | Diagnostic | Distinguish keyed and unkeyed PNG repeats |
| [#248](https://github.com/arnav-hiwarkar/effectcraft/pull/248) | `e0eda9561` → `0bf58b3b7` | C1 | Off | Recheck Classic 3D overlap and count GPU dispatches |
| [#249](https://github.com/arnav-hiwarkar/effectcraft/pull/249) | `9c00f0ff4` → `4c9860847` | C9 | Off | Fuse GPU LUT output with integer-depth rounding |
| [#250](https://github.com/arnav-hiwarkar/effectcraft/pull/250) | `2b5d9302f` → `510557ee9` | D2 calibration | Diagnostic | Report exact Auto calibration rates and gaps |
| [#251](https://github.com/arnav-hiwarkar/effectcraft/pull/251) | `8e7b879f9` → `9853040b3` | B5 | Default | Remove CPU Set Channels receiver clone for resolved external sources |
| [#255](https://github.com/arnav-hiwarkar/effectcraft/pull/255) | `606cefb09` → `e82a2fc1b` | C10 | Off | Retain tight AVC lookahead through seek preroll |
| [#258](https://github.com/arnav-hiwarkar/effectcraft/pull/258) | `56ab4844c` → `8218ba48d` | D7 | Off | Bound helper sessions through child exit |
| [#257](https://github.com/arnav-hiwarkar/effectcraft/pull/257) | `cdddf134a` → `dac6022bb` | D5 hidden | Off | Skip a CPU shape hidden by animated solid panels |
| [#260](https://github.com/arnav-hiwarkar/effectcraft/pull/260) | `40e862517` → `3c87a019a` | E4 | Off | Limit idle lookahead after unused packet payload |
| [#261](https://github.com/arnav-hiwarkar/effectcraft/pull/261) | `e62780f74` → `12d4637fa` | E3 | Off | Require workload evidence for bundled Auto rows |
| [#262](https://github.com/arnav-hiwarkar/effectcraft/pull/262) | `30eb8f502` → `a269dcad7` | E6 | Diagnostic | Suppress invalid AVC replay summaries on audio boundary mismatch |
| [#263](https://github.com/arnav-hiwarkar/effectcraft/pull/263) | `9b9bf0e33` → `bef6d9615` | E5 | Off | Count live windows before retaining idle RGB8 PNG scratch |
| [#264](https://github.com/arnav-hiwarkar/effectcraft/pull/264) | `d455e05ee` → `4e62071db` | E1 | Off | Fuse six 8-bit CPU Burn and Dodge modes. Verify animated parity and ≥10% lower whole wait. |
| [#223](https://github.com/arnav-hiwarkar/effectcraft/pull/223) | `86f5ee375` → `b5dcf68ae` | B3 | Off | Extend Classic shadow indexing. Verify zero bounded fallbacks, counted unbounded scans and ≥75% fewer visits with transmission order intact at 65 casters. |
| [#234](https://github.com/arnav-hiwarkar/effectcraft/pull/234) | `dbacfaac6` → `093b83ca7` | B9 | Off | Reserve native playback capacity. Test both loops with reserve and admission toggled independently, #236 wrap, refused jobs and paused export. |
| [#259](https://github.com/arnav-hiwarkar/effectcraft/pull/259) | `cb0c82fd4` → `364251ba5` | D1 GPU | Off | Sample blur maps directly. Verify two-slot fallback, physical adapter acquisition, fitted and self maps at 4.0 → 4.1 → 4.0, CPU parity and peak memory. |
| [#230](https://github.com/arnav-hiwarkar/effectcraft/pull/230) | `cc1410227` → `24d1e753d` | B16 | Diagnostic | Trace PNG proof costs. Verify Rust emission, 340 completed vs 1,024 refused visits, nested totals and ≤2% overhead. |
| [#237](https://github.com/arnav-hiwarkar/effectcraft/pull/237) | `f24234f9d` → `6be2a8f4d` | B14 | Off | Separate provider identity from wait diagnostics in sealed AVC tracks. Test corrupted packets, provider swaps and delayed drain. Keep shadow only until physical output agrees. |

**Two review records need reconciliation.** GitHub records #258 and #262 as merged. Their independent reviews still mention draft holds. **Luna** should capture the disposition and reviewer evidence before sign-off. **D7** must record H74, kill untested, and the risk that a third job changes provider, size or quality. Test three real jobs through cancellation and child exit. **E6** must show a forced boundary mismatch suppresses the summary and a delayed short tail preserves output. Scheduling agreement alone cannot prove mux or AAC correctness. Keep both off.

## Open work

Of the 45 PRs from #221 through #265, 39 merged and **six remain open**, including four drafts. Three earlier draft holds are tracked separately.

| Open PR at checkpoint | Owner | Remaining blocker and exit test |
|---|---|---|
| [#243](https://github.com/arnav-hiwarkar/effectcraft/pull/243) · `97e09e0f1` draft | C2 | Isolated admission tests cannot verify sinks. Run export `kept::automatic::` and `export_timing::` regressions. Strict WebM must refuse without media, optional WebM must report fallback, cached AVC/HEVC must open the required provider and refusal must preserve old bytes. |
| [#245](https://github.com/arnav-hiwarkar/effectcraft/pull/245) · `8d3486d50` | C6 | **Blocked.** The single-export fix still lets a concurrent PNG reservation change VP9 screen packets when cache headroom changes. Require byte-identical WebM across pressure and credit modes with competing jobs before measuring RSS. |
| [#252](https://github.com/arnav-hiwarkar/effectcraft/pull/252) · `4761f7257` draft | D4 repeat | Repair pins Software on all six renders. Synthetic tests passed. Run two visibly different projects with a real CLI and private cache. Require zero first hits, full repeat hits and fresh movie bytes and pictures. |
| [#253](https://github.com/arnav-hiwarkar/effectcraft/pull/253) · `9137f42b8` draft | D6 | Run `cancelled_preview_during_disk_lookup_preserves_the_replacement` in the UI crate. Check A → B → A hits and misses, exact settle and queue cleanup. Obtain draft clearance. |
| [#256](https://github.com/arnav-hiwarkar/effectcraft/pull/256) · `9d40f4526` draft | D3 allocation | All 896 direct harness tests passed. Cargo effects tests, all-target Clippy and paired export evidence remain open. Require ≥5% whole saving, actual CPU use, exact pixels and no RSS regression. Isolated 4K peaks cannot clear it. |
| [#265](https://github.com/arnav-hiwarkar/effectcraft/pull/265) · `ad7a3d791` | E2 | Review cleared opt-in upload reuse for leading Equalize. Verify adapter parity, whole-export time, size and peak RSS before promotion. |

**Outside the count**

- **Luna** keeps [#177](https://github.com/arnav-hiwarkar/effectcraft/pull/177) moved frames, [#178](https://github.com/arnav-hiwarkar/effectcraft/pull/178) shutter reuse and [#183](https://github.com/arnav-hiwarkar/effectcraft/pull/183) hardware ranges untouched. They require explicit clearance plus identity or exact calibration evidence. **Luna** must also decide the contested H49 encoder-hint overlap before dispatch. **L3** holds H15 for physical equal-quality results. See the tracker.
- **B7** has local particle work awaiting serialized tests and ≥10% faster stepping with exact order, lifetime and output across both grids and Repel controls.
- **F1** proposes comparing matte clipping with uniform colour runs in 2D motion blur. **F2** targets redundant Remove Grain readbacks where another frame supplies analysis. CPU analysis still makes this a mixed route. **L3** owns F3’s replay findings. In a synthetic test all 66 mock child launches inherited both #258 and #261 switches. Clear and record both for the default arm and verify the adjacent PC encoder digest before and after replay. This finding concerns provenance. No incorrect movie was demonstrated. **Mac operator** owes the external Mac Neon/Opus handoff with candidate, device and raw measurements.

## Next coding phases

Use Y1 and Z3 for file boundaries. For each change Luna checks the tracker, existing work, live claim, owner, baseline, numeric stop rule and a counterexample first. Review one reversible change at a time. Assign a measurement before implementation where the share of user wait is unknown.

### 0 · Make failures block qualification

1. **Y6/L1** changes the offline verdict so broken rig, matte and adjustment relations, collapsed identical scenes, missing evidence and forged success all fail. Preserve the clean control and historical reports. Then reject missing, duplicated, reordered or restarted slots in the paired reducer. A zero process exit alone cannot certify a speedup.
2. **R3** repairs the Auto refusal verifier for nested VideoToolbox reasons and rejects truncated, mixed or wrong-provider messages across all five APIs. **X7/C2** correct the CLI probe example and prove strict selection across GUI, CLI, saved queue, host and automation, including replay, source copy and followers. After uncertain submission, abort privately without switching providers.
3. **D5, L1 and L4** run Z3 cards 01–04 for last-copy cancellation, first Main10 divergence against an independent float reference, matched video byte brackets and chroma-only tile edges. **C6** resolves #245 before any new window policy. Block the affected path on a single wrong sample or damaged destination.

### 1 · Locate the cold bottleneck

- **X1/Y6** extend the four discovery windows to 60 and 300 frames at 1080p, raw and AVC, with one-hole, reveal, strict missing input and dense controls. **B18/B16** count real eligibility, declines, wasted draws and proof work. **X4/D5** compare cache detached, attached empty and active history before changing streaming admission. Stop if no cache-only refusal occurs or <10% wall is recoverable.
- **X2/X3** cross CPU and GPU rendering with Software and verified Hardware encoding in four direct comparisons, then measure shipped Auto separately. Use long unique AVC High and HEVC Main 8-bit, 30/300/1,800 frames, fixed audio. **L3/L4/L2** run Z3 05–09 for failed probes, sparse draw area, packing stalls, additional ProRes slice matches and temporal histogram demand. Charge first packet, batch stalls, last fence and drain. Choose the largest measured overrun.
- **X6/C1/E2** trace Classic overlap, Equalize, 3D Layer Instance and Compound Blur from source through masks, temporal reads, staging, host maps and retirement. Require actual hardware with `EFFECTCRAFT_REQUIRE_GPU=1`. **R2** owns sparse and dense controls, trim and device loss. **L4** keeps precision-sensitive Fractal on CPU until an exact reference passes. Try packed GPU output before direct sharing. Block direct import on any hidden copy, adapter mismatch or premature release.
- **R4, R5, R6 and R7** own visibility, Wasm, text/vector and colour respectively. Missing dispatch and exposure data block wider changes. Preserve reads, strict errors, depth, fuel, trap rollback, glyph coverage, HDR and transparent pixels. Require ≥10% recoverable whole wait before widening. **D3 architecture** needs ≥10% incremental savings in two regimes beyond local fixes before proposing a shared executor.

### 2 · Qualify delivery and hardware per route

| Owner | Evidence still required before widening the path |
|---|---|
| **R9/C10** · decode | Seek real long-GOP UHD through alternating cuts and sequential controls. Test repeated or absent PTS, reordered pictures, orientation, GOP seams and surprise cuts. Require #255 time ratio ≤0.90 target and ≤1.02 controls. Source-copy eligibility needs exact timing, configuration and seeks. |
| **X5/L2** · codecs | For loops compare encoder state, rate debt, GOP and timestamps even when pixels match. Measure ProRes after whole holds with alpha, dirty final row and quantizer controls. Require identical packets, ≥2× encode and ≥1.25× whole. Check raw MOV padding, GIF disposal and delays, AVC, HEVC, AV1 and VP9/WebM including alpha, drain and independent play. |
| **R8/D5** · audio | Reproduce repeated Opus/FLAC pulls and conform races. Check continuous AAC, priming, padding, effects preroll, WAV/AIFF PCM, mux order and marker skew <15 ms. No new audio shortcut until a measured exposed cost and exact reference exist. |
| **L5/X4/R7** · Z3 10–12 | Cancel the middle queue follower, bound pending browser files through delivered blob/archive, and separate EXR preparation from block writes. Verify PNG, JPEG, TIFF, Targa and EXR sequence order, packing, compression, alpha, colour and final sync. |
| **X3/L3** · hardware | Start with moving HEVC and title on physical Apple VT and Windows NVIDIA, then each claimed QSV, AMF or VAAPI device. Match the retained child, codec, dimensions and adapter during movie frames and drain. A PC bridge probe alone must fail strict CLI Hardware. Score 8-bit AVC High and HEVC Main only for bundled Auto. Keep other profiles and browser results separate. Bind adapter, driver, helper, profile, rate, length, intent and actual workload. Test missing helper, stale table, busy, power change, delayed tail and mid-job loss. Reject range extrapolation. Fleet throughput and single-movie latency need separate results. |

### 3 · Earn reuse and protect interaction

- **B17/D2 identity** replay all 15 historic cases against two fresh bypasses. Require ≥64 histories in each of eight families, zero false authorizations, 100% dirty recall, ≤2% missed eligible duration and detection of all critical and ≥98% overall mutants. Attack undo, one tick, source replacement, eviction, torn writes and restart. #228 covers one family.
- **R1/C3** need 500 consecutive consented histories including seeds and failures. Stop broad preparation if even ideal prediction saves <10% of summed wait or helps <15% of edited exports. **B14/D5** then test one complete AVC donor over changed audio against best existing replay. Keep coupled rate history whole. Mixed constant-quality reuse remains blocked on identity, all 256 masks × two worker widths × two codecs and ≥1,920 clean player seeks.
- **D1/B9** must demonstrate funded foreground progress with a paused writer, one warm frame, 11 holes and 24 exact displays. **D4/C5** test camera switches, hidden panes and cancellation across 10,000 schedules. **Y1/C6** run pressure tests through final reader release, including slow first frames, shrink, failed sinks and delayed callbacks. Count shared allocations once and record private, process-tree, GPU and spill peaks separately.

## Release checklist

All boxes are open for this candidate. Use Y5 for the target-specific checks and Y6 for the trial record. An unsupported optional path can be excluded only after its owner proves it unreachable in the shipped configuration and verifies the fallback. An unverified shipped path blocks that target.

- [ ] **Luna and independent reviewer** freeze candidate and previous known-good SHA, reconcile #258/#262, review every changed tip, dependencies and reverts. Record H-item, user, regime, measured cost, maintainability, fallback counters, kill status and one-change rollback. Keep held drafts untouched.
- [ ] **Z2** builds from a clean checkout with serialized Cargo, workspace TMPDIR and one job after pressure subsides. Record commands, exits, toolchain, target, flags, lock, patches, allocator, helpers and binary hashes. Run formatting, affected all-target Clippy and tests for project, effects, render, GPU, export, UI, helper-host, host, media, plugin and CLI, plus PNG/export-pair suites and local affected gates against the ledger base. Check layers, assets, lock patches and WASM. Build locked release desktop and CLI for each offered target. Verify packaged executables. No hosted jobs.
- [ ] **Y6/X1** compare stock to stock separately against 0.27.1 `2a24a6de4`, the ledger base and the relevant integration parent. For patch attribution use control stock/patched A/B and candidate stock/patched C/D, measuring A/C, A/B, C/D, B/D and A/D directly. Keep allocator variants separate. Pin input, font, LUT, project, driver, settings and destination state. Cold means fresh process, empty application stores and destination, zero idle work and recorded OS/driver cache state.
- [ ] **Y6** separate 29 regression projects, 34 discovery cases and ≥15 blind independent full projects per claimed codec and regime. Run ≥5 balanced ABBA/BAAB blocks per scene and contrast, 20 launches minimum. Reject whole blocks for external swap, >3% steal or >5% control drift. Preserve candidate failures and pressure. Reject tracing that changes dispatch or costs >2%. Time untraced through publication and exit including probes, failed attempts, audio, flush and cleanup. Verify independently after timing.
- [ ] **Y6** report matched block totals, scene medians, geometric mean, ratio of summed waits, worst scene and project/session-clustered 95% intervals. Publish route counts, declines, quality, size and simultaneous peaks next to wall time. Separate shipped Auto with normal disk cache, CPU/disk-off and forced trials. Hold incomplete aggregates and unexplained >5% scene losses.
- [ ] **X4/R7/R8** compare deterministic bytes or predeclared native samples, every frame, crop, alpha, depth, HDR/range, timestamps, PCM and seeks. **X3** evaluates intentional codec changes separately on the same original with ≥4 overlapping rate points, measured bits, Y/U/V, low-tail VMAF, frame zero, text, bands and seams. Hold crossing curves. Apply worst-case BD-rate limits +2% and Main10 +1% or stricter intent gates. Require helper ≥1.5× encoder and ≥1.30× whole vs patched software before the separate Auto gate. Apply X3 on ≥18 independent timelines including the stricter VT ≥8.9× same-target screen and nonpositive BD-rate on every curve. No unqualified win on a confirmed quality, size or memory regression.
- [ ] **D4/D5** open an older project copy, edit, preview and scrub during export, undo, save, reopen and repeat via GUI, CLI and automation. Verify keyboard focus, accessible status and root restrictions. Inject missing media, low memory, disk full, corrupt cache, device/helper loss, cancellation during drain and interruption before replacement. Require the prior destination intact, no false success, no leaked grants and a correct retry.
- [ ] **Luna** owns packaging until a maintainer accepts it. Prove independent fork identity, disabled or fork-only updates, isolated profiles and caches, and unprivileged side-by-side install, launch, upgrade, recovery and removal for each offered platform. Verify Windows installer scope, macOS slices and signatures, Linux update metadata or web origin, worker, offline upgrade and download. **Project lead** checks payload rights, branding, notices and support ownership.
- [ ] **Luna** rehearses rollback with the previous verified package and profile copy. Reject incompatible cache generations. On wrong output, crash, data loss, silent decline, failed reproduction, met kill criterion, duplication, rights problem or regression, disable immediately if that restores safety, otherwise revert the isolated change. Record the witness and owner in the tracker. Require a new candidate and regression proof before re-entry.
- [ ] **Luna** attaches the redacted evidence by target, including source and package digests, commands and omissions, exposure, worst result, exclusions, fallback and rollback. Recheck head and hashes. **Project lead** must separately authorize signing, tagging or publication. This plan authorizes none of them.

## Decisions for maintainers

These are open choices based on the hardware study, GPU integration notes and codec assessment. The proposed division of work grants no permission to spend, distribute or change policy.

| Decision owner | Decision needed | Safe position until resolved |
|---|---|---|
| **Project lead** | Choose the primary 5× denominator, representative project mix and supported targets. Secure consent for blind projects, the reported comparison job with exact settings and 500 edit histories. | Y6 reports release-relative and incremental results separately. No prevalence or general speed claim. |
| **Project and policy leads** | Allocate physical devices and operators. Project lead coordinates Mac access with Mac operator and Intel/AMD coverage. Policy lead confirms Windows NVIDIA availability. Name owners for driver exclusions and repeat calibration. | X3 keeps missing devices unqualified. A software adapter cannot clear a device row. |
| **Project and policy leads** | Decide who owns, packages, signs, updates and supports the helper. Resolve #4240 hook ownership and #805 coordination, craft-libs patch/revision policy and any intentional byte changes. | Luna keeps stock as the release control and patched experiments separate. No upstream changes or helper distribution. |
| **Project and policy leads** | Define the Auto quality promise, calibration authority, adapter preference, graphics, 4:4:4, alpha and archival behavior. Decide how to label deliberately lower-quality modes. | R3 keeps exact verified rows only. No range expansion, silent substitution or “best hardware” claim. |
| **Project lead** with **Policy lead** on policy | Resolve SDK, helper, redistribution and patent review, including NVIDIA runtime loading, SVT-AV1 and any commercial x265 proposal. Decide whether measured transport overhead >5% warrants reopening RFC-0031. | X5 excludes unresolved binaries and dependencies. Keep the current process boundary and safe Rust. No purchase, new unsafe code or implied licence approval. |
| **Project lead** | Approve fork identity, target list, signing authority, support and rollback owner after the checklist passes. | Luna limits activity to internal fork qualification. Distribution remains on hold. |
