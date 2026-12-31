# EffectCraft factory — continue on Arnav's Mac

Date: 2026-12-30. Fork only: `arnav-hiwarkar/effectcraft`, branch `10wh/all`,
head `750bfd576b52cb87256c9492f78f22a6a3e96ab8`. Storytold untouched. Fork CI off.
Deadline for code scope: 2026-12-31 11:28 IST. Proven 5x/full-GPU/best-HW is NOT
claimed — modelled only until physical Mac receipts exist. That is exactly what
the Mac run is for: real GPU + VideoToolbox hardware encode/decode.

## Setup on the Mac

```bash
git clone https://github.com/arnav-hiwarkar/effectcraft.git
cd effectcraft
git checkout 10wh/all
git rev-parse HEAD   # expect 750bfd576b52cb87256c9492f78f22a6a3e96ab8 or newer
```

Docs live in the repo under `docs/render-engine-plan/` (FACTORY-NEXT.md,
master plan, research). Requirements/ledger/quality-gate originals are on
Eve's VM in `~/workspace/effectcraft-10wh/` — ask Eve to paste any of them,
or work from the in-repo docs.

## First jobs on the Mac (in order)

1. Integrated workspace check as the sole cargo job (it kept timing out in
   Eve's serialized queue): `cargo check --workspace`, then the linked test
   suites for #311/#314/#318.
2. #314 conflict: it conflicts with merged #318 in `crates/gpu/src/effects.rs`.
   Resolve, independent review, rerun cargo suites, merge only on GO.
3. Physical validation (MAC-VALIDATION.md, re-pin to current head): paired
   receipts vs v0.27.1, 5 pairs, pinned SHAs, frame parity, valid counters.
   VideoToolbox HW encode/decode forced + Auto calibration receipts.
   GPU residency/auto-grade (#318) with a real adapter — comparisons were
   SKIPPED on Eve's headless VM.
4. GOP (#268): measured slower with duplicate decode on Linux small-CPU and
   720p; promotion rejected, flag stays off unless Mac measurement reverses it.

## Rules that carry over

- Merges only when good/done under the quality gate: user value +
  maintainability, measured/modelled labels, numeric kill criteria, risky
  work flag-off, wrong frames fail, independent review before merge.
- Hardware encoding is a choice (Auto/Hardware/Software x intent). Auto only
  after probing + quality calibration, with fallback and receipt. Forced
  modes never silently overridden.
- Byte-output changes fine if better; unsafe Rust fine; licences/helpers are
  Arnav's to obtain — flag, don't stall.
- No perf claims without measurement on the machine named in the claim.
- Held drafts #177/#178/#183 stay held. Docs-only PRs #269-276/#278/#280/#281
  unmerged unless Arnav says otherwise.

## Paste-ready prompt for the Mac agent

You are my engineering factory lead on my Mac. Continue the EffectCraft
render/export factory in my fork arnav-hiwarkar/effectcraft on branch
10wh/all (head 750bfd57 or newer). Storytold is untouched, fork CI stays off.
Goal: best rendering engine/exporter/encoder — ~5x faster cold vs v0.27.1,
full GPU rendering, best hardware encoding/decoding (VideoToolbox here),
precompute/repeat reuse, everything integrated, nothing deferred. Read
docs/render-engine-plan/ in the repo first. First: integrated cargo check
--workspace as sole cargo job; resolve #314's conflict with #318 in
crates/gpu/src/effects.rs with independent review; then physical Mac
validation — paired receipts vs v0.27.1 (5 pairs, pinned SHAs, frame parity),
forced/Auto HW encode+decode receipts, real-GPU checks for #318. Merge only
quality-gate GO work (measured/modelled labelled, risky flag-off, wrong
frames fail, kill criteria numeric). No perf claims without measurement.
Report verdict first: done/who/blocked/next with numbers.
