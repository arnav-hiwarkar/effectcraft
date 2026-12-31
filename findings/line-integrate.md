# Sibling interfaces at 4775587132

## Proposed addition to SHARED-CONTEXT.md

30 Dec 2026 · [fork base](https://github.com/arnav-hiwarkar/effectcraft/commit/4775587132489d8f6d12763f705e78a6dc982414) · 42 first-parent commits since 9eacb786c, including checker #267. **HOLD integrated qualification.** Six restart drafts and six code snapshots apply together. Rust combination UNBUILT. Keep all 26 previously audited experiments off, new trials opt-in, #177/#178/#183 held. Luna alone merges. Recheck changed tips before relying on this snapshot.

- **HWENC and precompute** must enforce the encoder choice before replay. A software cache hit cannot satisfy Hardware. Keep AVC audits advisory.
- **HWDEC and GPU** must report decode, picture work and encoder import separately. A decoder surface or reused upload proves only that stage.
- **Worker and memory** must distinguish queue slots from bytes. Preserve one foreground miss during a paused export without granting idle work the same priority. #245 failed its warm wait gate. #268 remains a per-job estimate.
- **Proof** must preserve failed launches, device and fallback evidence, and fresh controls. #267 validates comparison evidence. It cannot prove a particular route ran. No speed claim or requirement change.

## Conflicts and acceptance tests

Paths below are relative to the fork. The following are proposed checks for the owning lines. Only the checks in the evidence section ran here.

| Boundary | Conflict and owner | Test that blocks integration |
|---|---|---|
| HWENC × precompute × worker | #239 handles CLI intent. #243 changes export admission in `export/src/{lib,hardware,kept}.rs` under `crates/`. Carry the original choice across the worker boundary. Keep the prior destination until successful drain and publication. | Seed complete software AVC and HEVC histories. With a missing helper, both strict selectors must refuse, preserve destination bytes and emit no success. Software bypasses hardware. Only Auto may decline before submission with a reason. Run the CLI witness and export admission tests independently. A CLI refusal can occur before export sees the job. |
| HWDEC × GOP × GPU | #268 adds decoder selection to `Cx` in `crates/export/src/pipeline.rs`. Independent cursors require one stable native movie on the strict CPU route. HWDEC protects parked windows in `crates/media/src/craft_source/hardware/seek.rs`. Keep these trials separate. | Unset `EFFECTCRAFT_HW_DECODE` for a CPU control because presence enables the probe even with value 0. For the HW trial enable prefetch, toggle `EFFECTCRAFT_HW_KEEP_REVISITS`, revisit a parked frame, then age it out. Check ordered pictures, PTS, prediction restart and fallback. An accelerator or proxy must decline the independent cursor path. |
| GPU × effects × proof | #265 Equalize and the new auto-grade switch share the histogram input. The GPU owner must invalidate a borrowed upload after edits or coverage growth. GPU execution can bypass #256 CPU Sharpen entirely. | Cross `EFFECTCRAFT_GPU_EQUALIZE_INPUT` and `EFFECTCRAFT_GPU_AUTO_GRADE_INPUT` on a physical adapter. Compare clean, modified and expanded layers to CPU, count uploads, readbacks, fallbacks and imports. Separately force #256 CPU misses and compare all output hashes, wall and peak RSS. |
| Worker × #253 × precompute | Both playback walks in `crates/ui-egui/src/app/prefetch.rs` use the slot hint. `Frames::request_with` owns live admission. #253 cancels a superseded local miss after disk lookup. Keep replacement scheduling and idle grants separate. | Cross reserve, prefetch admissions and cancellation on/off. Pause the writer with one warm frame and 11 holes. Demand 24 exact displays across wrap. Cancel during lookup, check replacement, resume and drain. Reject stale publication, starvation or leaked charges. A thread test cannot qualify a separate process. |
| Worker × #245 × #268 | #245 samples registered cache bytes. #268 samples free RAM per job. Neither reserves memory for the other. Process-local credits also cannot bound a worker process tree. | Run concurrent jobs with slow first frame, cancellation and delayed release. Count shared allocations once through final reader release. Report child, GPU and aggregate peaks. In the local restart-245 trial warm PNG waits rose 33.3% and 10.9% with credits off/on despite matching hashes. Both exceed 2%. Reject promotion. |
| Precompute × #252 × proof | #252 pins silent software H.264 and imports `decode`, `digest` and `job_env` from export-pair. The sealed-track audit compares a donor against two independent fresh captures. Host counters in the proof trial screen process pairs separately. | Run the six real #252 CLI exports with a visible edit. Compare ordered pictures and bytes. Require both repeat hits, no stale interior frames and two agreeing fresh controls for sealed reuse. Reject interrupted or mismatched evidence. Use host counters on both runner and comparator. Preserve swap and >3% steal failures. Never count a shadow match as delivered reuse. |

## Evidence and limits

Verified fork ref with `gh`. In a disposable Git index initialized with `git read-tree 4775587132`, applied each `git diff --binary 4775587132...TIP` using `git apply --cached` in this order.

| #243 | #245 | #252 | #253 | #256 | #268 |
|---|---|---|---|---|---|
| 216f6e2b07 | fd96045f36 | 0aa350b530 | 340de6c2ef | f999b5c853 | 7c16211b8c |

Then applied local diffs against the same base in a copy of that index. Snapshot identifiers below are Git blob hashes of the captured patches, including work in progress. They are not PR commits.

| Line | Checkout HEAD | Patch blob prefix |
|---|---|---|
| Worker | fe0480939b | 41fd59f561a1 |
| Proof | 4775587132 | 85bc1d577921 |
| GPU | a6689a5952 | e992c714a16c |
| HWDEC | bc66c8ebcb | 9dce6cce8252 |
| Precompute | 3386f6f7d5 | 85d3cb6a3bfa |
| HWENC | 4775587132 | b87a2ef26df9 |

**37 files, all patches applied, cached whitespace check passed.** Shared files had distinct hunks. #243 edits the missing receipt label while #268 edits context initialization and footage selection in pipeline.rs. #253 and Worker share frames.rs and frames/tests.rs. #252 and Proof add separate sections to the export-pair README already updated by #267. No merge or branch composition committed.

- In the six-draft snapshot, from bench, `python3 -B -m unittest test_ci_gate test_matrix_evidence test_hevc_matrix` passed 43/43. The first isolated run lacked corpus imports. Set BENCH and PYTHONPATH to the checker fixtures from restart-checker (census, corpus and corpus_report from b37afe02c, gen, repeat and movie_gate from 486c019cd).
- From bench/export-pair, `python3 -B -m unittest discover` passed 97/97 with the six drafts and 99/99 with all six sibling patches added. The initial bench-only copy lacked encoder_oracle. Restored the base helpers/ffmpeg tree for both runs. Counts overlap.
- Local logs and captured patches are under `factory-next/tmp/integrate.MsLO/` (gate.log, pair.log, refresh.log and *.v2.patch). See [merge preparation](https://github.com/arnav-hiwarkar/effectcraft/pull/272) for the separate readiness review.

Documentation only. No runtime changes, dependencies, new licences or measured user benefit. No Rust run on this temporary index. Keep affected crate tests and workspace verification on the serialized Cargo queue with workspace TMPDIR and one build job. Require fresh CLI counters and physical device evidence before promotion. Stop on a wrong frame, silent substitution, data loss or regression. Disable the offending trial or have Luna revert its isolated tip.
