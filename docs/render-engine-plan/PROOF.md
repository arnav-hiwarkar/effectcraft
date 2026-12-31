# H01 · PROOF qualification cards

At fork `4775587132489d8f6d12763f705e78a6dc982414`, #267 supersedes the
picture-checker warning in [the factory plan](FACTORY-NEXT.md).
**Hold all 26 experiments.** An offline checker pass qualifies the instrument
only. No current cold speed, path coverage or hardware result is established.

## P0 · Freeze inputs and prove the checker — Y6 / Z2

Archive these revisions and record the actual binary hashes before running.

| Role | Revision | Question |
|---|---|---|
| Product reference | `2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd` (workspace 0.27.1) | How much wait did users save since this version? |
| Factory entry | `9eacb786c508e9b3e8b828af77b6418f0f0e0db5` | What changed during the factory? |
| Integration parent | `779724a89e3a570e6a1f92bd93036850f0275dae` | Did #267 change measurement? |
| Candidate | Fork SHA above | What ships with every trial unset? |

For a later change replace candidate and parent with its exact tips. Compare
stock to stock separately for each reference. For dependency attribution
build reference stock A and patched B, candidate stock C and patched D.
Observe A/C, A/B, C/D, B/D and A/D directly. Do not chain ratios. Keep
allocator changes separate. Save lockfile and repair diffs, toolchain,
target, flags, helper versions and image hashes. Unavailable stock leaves
that comparison open. Never substitute a repaired build without labelling it.

Run from the fork root with the archived benchmark commits available locally.
The pinned Python imports are absent from this tree.

```sh
set -eu
BENCH=$(mktemp -d)
export BENCH PYTHONPATH="$BENCH"
for f in census corpus corpus_report; do
  git show "b37afe02cf29146e8a8a12b7387a45f8f9a58d0e:bench/$f.py" > "$BENCH/$f.py"
done
for f in gen repeat movie_gate; do
  git show "486c019cdd8cf24e9835091876913c64e688c9b6:bench/$f.py" > "$BENCH/$f.py"
done
(cd bench && python3 -B -m unittest test_ci_gate test_matrix_evidence test_hevc_matrix)
(cd bench/export-pair && python3 -B -m unittest test_compare)
```

Stop if the clean control fails or shared rig, matte or adjustment damage,
collapsed pictures, absent decode evidence or forged PASS survives. Keep raw
receipts. Launch IDs catch accidental splices but cannot authenticate evidence.

## P1 · Separate screening from confirmation — PROOF code / Y6

Preserve the five alternating pairs in [the screen](../../bench/ci_gate.py).
Add a separate block reader beside [launch validation](../../bench/paired_launches.py).
Freeze one manifest before launch with project, media, font, LUT and settings
hashes, route, driver, host session, randomized contrast order and seed.
Key each raw observation by manifest, contrast, scene, block, attempt, slot
and arm. Bind process exit, produced artifact hash, reference and decode
receipt to that key. Recompute verdicts from raw evidence.

* Require at least five complete ABBA or BAAB blocks per scene and contrast.
  Alternate starts and balance the extra start across projects. Twenty fresh
  processes minimum. Two concatenated ten-launch screens must fail.
* Accept a complete control. Reject a duplicate slot, swapped same-arm rows,
  changed binary, absent sidecar, restarted half block or missing project.
  Hold the aggregate for any failure. Preserve timeouts and failed launches.
* Quarantine an entire block for external swap, steal above 3% or control
  drift above 5% (absolute change from first to second control divided by
  first control). Log and rerun it. Candidate-induced pressure counts against
  the candidate. Never trim a slow pair.

## P2 · Build the corpus in order — X1 / Y6

| Set | Work and adversarial control | Exit |
|---|---|---|
| Regression | Pinned corpus, 15 + 5 + 9 projects, 27 AVC, alpha PNG and deep HEVC. Check all 2,130 frames per pass including footage audio and #267 picture relations. | No unexplained difference. Five contrasts at 20 launches cost 2,900 processes and 213,000 frames per route and host. |
| Discovery | Keep 34 delivery cases. Extend hidden/exposed and pre-echo/pre-blur at 1080p, 60 and 300 frames, raw and AVC. Sweep 1, 2 and wide workers, partial cover, reveal, one hole, missing strict input, demo, moving, 4K and ProRes. | Observe a hit and a refusal or visible difference per optimization. Stop a 5× mechanism if perfect removal cannot recover 80% of exposed wall. |
| Confirmation | Before tuning split by creator and lineage. Seal at least 15 independent full projects per codec and regime, at least 18 for hardware. Include titles, dense noise, sparse motion, nested masks, 3D shutter, expressions, plugins, VFR audio, long GOP, odd sizes, alpha and deep colour where supported. | One vote per project. Disclose unsupported cases. Retire a set once used for tuning. Missing rights, media or hardware leaves coverage open. |

[The CPU driver](../../bench/export-pair/src/main.rs) has a 90-frame default
composition, motion ending at 60 and a short reference limit. Add opt-in
fixtures spanning at least 312 frames for start 12 plus 300. Extend the
reference equally. Ablating an occluded effect must leave hidden output
unchanged and alter the exposed control. Assert late motion for echo. Keep
legacy fixtures intact. Synthetic footage cannot qualify real seek or decode.

## P3 · Join counters to the actual wait — X4 / line owners

Run the shipping CLI or desktop with normal Auto and disk settings first.
Separate CPU/disk-off and forced routes. Cold starts with a fresh process,
empty application stores and destination, zero idle work and logged OS and
driver cache state. Time untraced from launch or button through publication,
flush, cleanup and exit where applicable. Include probes and retries.
Collect a matched traced twin. Reject attribution if routing changes,
trace overhead exceeds 2% or less than 98% of wall is explained. Join spans
on a monotonic clock and report overlapping time once.

For each attempt and stage record logical unit ID, requested and actual route,
eligibility, decline reason, start/end, bytes and terminal status. Count
each offered unit once as ineligible, declined before start or started.
Partition starts into completed, failed and cancelled. Link retries as new
attempts and count fallback edges separately. Reconcile to delivered frame
IDs and independent output counts. Missing counters are unknown. Zero default
hits or an unexplained fallback blocks promotion.

| Owner | Record per matched run | Fault injection and stop condition |
|---|---|---|
| HW encode / decode | Auto, Hardware or Software, probe, calibration key, engine, imports/copies, seeks, decoded and discarded preroll, queue depth, drain | Missing helper, stale driver, mid-job loss, B-frame seek. Forced Hardware must run there or explicitly refuse. Any wrong timestamp or silent substitution fails. |
| GPU | Device, picture operations by placement, culls, ROI, transfers in both directions, fence waits and peak allocations | Oversized plane, unsupported effect, device loss, dense redraw. Full GPU requires physical evidence, 100% accounted on device and zero CPU picture operations. |
| Worker / memory | Scheduled input to correct display and exact settle, misses, underruns, blocked grants, GOP lanes and simultaneous process-tree RSS, private, device and spill peaks | Pause writer, shrink memory, cancel before replace, fail sink. Preserve destination. At least 1,000 arrivals per group, p95 ≤0.80× control, export ≤1.02×, zero stale frames, stalls or new underruns. Isolate #268 with EFFECTCRAFT_GOP_RAM unset/set. |
| Precompute / repeat | Last edit through playable file and click wait separately, idle CPU used/abandoned, disk writes wasted, dirty recall, false hits | Compare passive, bounded and unlimited over 500 consecutive consented histories including failures. Edit audio and invalidate a donor. Shadow only until zero false hits and 100% dirty recall. Require ≥70% useful CPU, ≤20% wasted writes, ≤3% preview penalty and interruption p95 ≤50 ms. |

## P4 · Decide one claim at a time — Y6 / independent reviewer

Verify after timing. Compare deterministic bytes or predeclared native samples
for every frame, alpha, crop, depth, colour metadata, PCM, timestamps and seeks.
Any wrong output, crash, data loss or confirmed quality, size or memory regression
kills promotion. For intentional codec changes keep a separate equal-quality
report with at least four overlapping measured rate points, Y/U/V, low tails,
text and seams. Hold crossing curves. Apply [the stricter hardware gates](FACTORY-NEXT.md#release-checklist)
including Auto ≥1.5× whole versus qualified software. No extrapolation across devices.

Report summed matched control wait divided by summed candidate wait for the
frozen mix, per-scene medians, geometric mean and worst scene. Resample whole
paired blocks clustered by project and host session for 95% intervals.
Require lower speed bound ≥5 for a cold 5× claim or ≥1/0.90 for a 10% saving,
dense upper time ratio ≤1.02 and no unexplained scene loss above 5%.
Test exact equality and one nanosecond over budget. A 100 s control and
20 s candidate meet only the point threshold. A 21 s candidate misses it.
Hold wide intervals. Disable a failed switch or revert its isolated change
through the coordinator and retain the witness for re-entry.

### Frozen trial inventory

Each entry is a PR, so #224 and #236 share one switch. Test one change at
a time against unset, starting with #235 and #255. Recheck the two default
changes #221 and #251 separately. No promotion follows from this inventory.

| Qualification target | PRs held off |
|---|---|
| CPU, storage and desktop (17) | #222 #223 #235 #238 #246 #257 #264 #255 #263 #226 #233 #224 #236 #234 #241 #242 #260 |
| Physical graphics (6) | #231 #232 #248 #249 #259 #265 |
| Real encoder sessions (3) | #237 #258 #261 |
