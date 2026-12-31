# Render Engine Plan — #4301 integration

Research/design docs for making EffectCraft's render engine faster and better,
kept on this fork (`arnav-hiwarkar/effectcraft`, base `10wh/all`) to work on
and release from. Ideas/designs only — code gets written fresh for the new
engine. Source issue: storytold/effectcraft#4301 (full text in
[issue-4301.md](issue-4301.md) as reference).

## Verdict

One consumer-driven bounded DAG; preview/proxy/thumbnail/scopes/export are
sink queries with fidelity contracts; delivery segments are cache nodes; one
memory governor; export = linking work already done idle (precompute before
the button, live encoder session, repeat-export reuse). Replacement competes
against the best small change, gated slices, not a blank rewrite. No general
cold 10× demonstrated — modelled: title PNG 6.2–7.9×, demo AVC 2.0–3.1×,
hidden slice 5.6–12.5×, scrub 1.25–2.5×, repeat 10–30× held on correctness,
precompute first-click ~10× / session ~1.1× vs 0.27.1.

## Start here

- [PROOF.md](PROOF.md) — baseline, corpus, counter contracts and qualification cards after #267

- [OVERVIEW-4301.md](OVERVIEW-4301.md) — concise overview, agree/disagree, better/worse
- [MASTER-PLAN-4301.md](MASTER-PLAN-4301.md) — full phased plan, kill criteria, decisions
- [ESTIMATE-4301-STACK.md](ESTIMATE-4301-STACK.md) — stacked multipliers by regime, why we missed it
- [factory/FACTORY-SYNTHESIS.md](factory/FACTORY-SYNTHESIS.md) — 14-researcher synthesis
- [factory/WAVE3-SYNTHESIS.md](factory/WAVE3-SYNTHESIS.md) — deep follow-up round
- [factory/PR-IDEAS-VERDICT.md](factory/PR-IDEAS-VERDICT.md) — open-PR idea takes
- [factory/h-precompute-before-button.md](factory/h-precompute-before-button.md) — precompute/live-encoder
- [Precompute and repeat qualification](PRECOMPUTE-REPEAT.md) — eligibility, identity checks and worker handoff

## Phases

0. Truth: compile verdict, censuses, measurement/proof corpus
1. Shadow planning + reuse shadow-only (trust replay ≥512 histories, one false hit blocks)
2. Bound + avoid: one governor, hidden/occlusion skip, cancel stale preview
3. Bottleneck-parallel: Classic 3D/collapsed, WASM ABI, packed sink, GPU placement
4. Conservative linking: soundtrack-first reuse, live encoder session, HW Auto calibrated
5. Bigger bets: graph compiler/fusion, retained vector scene, temporal AOVs, perceptual delivery, remote CAS

## How to work / release

- Work on branches off `10wh/all`; docs here are the design record — update
  them as measurements land (measured/modelled/unmeasured labels, no invented speedups).
- Quality gate: user-value + maintainability, numeric kill criteria, risky
  work flag-off, wrong frames fail.
- Hardware encoding is a choice (Auto/Hardware/Software); Auto only
  probed/quality-calibrated with fallback + receipt.
- Upstreamable slices vs fork-only experiments stay separated; memory/plugin/
  encoding/exporting proposals go through maintainer planning before upstream PRs.

## All files

Top level: astra1-4301-audit, astra2-thought-not-done, astra3-system-design,
gemini1-external-steal, gemini2-product-proof, tentacle-issue-read,
tentacle-search, browser-research, issue-4301 (reference).
Factory rounds a–v, tentacles, PR sweeps/checks: see [factory/](factory/).
