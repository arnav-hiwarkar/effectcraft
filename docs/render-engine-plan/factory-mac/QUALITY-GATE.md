# QUALITY GATE — EffectCraft 10WH factory

Arnav, 2026-12-28 00:24 IST: work must be sensible, valuable and good;
the product better for users, the system better to maintain. CI on
`10wh/all` is disabled and stays off — **this gate replaces CI**. Mergers
merge when good/done, not merely when a tip exists. Fork
`arnav-hiwarkar/effectcraft` `10wh/all` only, never storytold.
A failed box = fix, flag off, hold, or kill. Never argue the box away.

## The two tests (every item, every merge)

**User-value test** — all must be answerable in one line each:
- [ ] Who benefits, doing what, in which regime (cold / iterative /
      cuts-only / HW / sparse…)? "Faster in general" fails.
- [ ] Gain is stated on the whole thing the user waits for (whole
      export, or wall-from-last-edit for idle/repeat work), with
      denominator — isolated-path gains labelled as such, never sold
      as whole-export.
- [ ] Quality, size, memory and correctness cost stated alongside speed.
      Faster-but-worse (quality/size/RSS) is a trade-off to flag, not
      a win to claim. Wrong frames/bytes = fail, full stop.
- [ ] It actually fires on the default path a user hits (no silent
      decline: GPU/disk-cache/default settings checked), or it is
      honestly labelled opt-in/flag-off and counted as such.

**Maintainability test** — the next maintainer must thank us:
- [ ] Net simpler, or complexity bought is named and paid for by the
      measured gain. Prefer deleting/replacing over adding alongside.
- [ ] No junk: no dead code, no commented-out code, no duplicate
      implementation of something that exists, no speculative
      abstraction, no drive-by refactor/format churn in a feature PR.
- [ ] One clear owner and one clear home (module/crate) for the code;
      names say what it does; invariants written where they're enforced.
- [ ] Unsafe Rust quarantined small, with the safety invariant stated
      and a safe fallback; no new `unsafe` spread through callers.
- [ ] Revertable as one PR/tip without unravelling neighbours.

## 1. Research tentacle — before assigning

- [ ] Novelty-checked against `HYPOTHESIS-TRACKER.md` + `research-*.md`;
      duplicates merged into the existing H-item, not re-assigned.
- [ ] Tracker row exists: H-number, EV rank, regime, owner-now,
      evidence label, next test. Unowned top-EV before new lanes.
- [ ] Mechanism + user problem in plain words; if the share of wall
      time is unknown, assign the census/measurement first, not code.
- [ ] Numeric **kill criterion** and promote criterion up front,
      plus a bad-conditions / prove-wrong test (edit-after-cache,
      disk-full, quality-at-equal-size, default-settings firing…).
- [ ] Scope capped: named owner lane/branch, base = current `10wh/all`
      head, expected files/size, one hypothesis per worker.
- [ ] Licence/helper needs flagged in the assignment (name + licence).
      Arnav obtains licences/helpers — never stall on them, never
      silently vendor code whose licence nobody has named.
- [ ] Not held/contested: drafts #177/#178/#183 stay held; contested
      items (e.g. H49) need a planner call before lanes open.

## 2. Worker — PR/tip "ready" definition

Ready = PR into `10wh/all` (or published tip) whose description has:
- [ ] H-number, regime, and the user-value + maintainability answers.
- [ ] Evidence label, honestly: **measured** (this project, regime +
      denominator + baseline SHA named) / **modelled** (arithmetic or
      external numbers, ranking only) / **unmeasured** (code-only).
      No speed claim without regime + denominator; modelled ≠ measured.
- [ ] Kill criterion result: met / not met / not yet testable — and
      if met, the verdict is KILLED, not a PR (see §4).
- [ ] Correctness evidence proportionate to risk: byte/pixel identity
      or quality-at-equal-size where output changes; fallback/decline
      path exercised; bad-conditions test result or why impossible here
      (headless VM ⇒ "needs Mac/AnayPC" stated, not implied done).
- [ ] Tests: new/updated tests for new behaviour, or explicit
      "no test because …" the merger can judge. Docs/comments updated
      where behaviour, flags or invariants changed.
- [ ] Build evidence as the lane's rule allows (serialized cargo only,
      workspace TMPDIR): command + result, or labelled UNBUILT.
      UNBUILT merges only flag-off / docs / tests / instrumentation.
- [ ] Risky = flag-off by default: anything that can change output,
      quality, memory or stability ships opt-in or Auto-gated with
      automatic fallback, until measured + correctness-proven.
      Declines/fallbacks are counted/logged, never silent.
- [ ] Diff is clean: no dead/duplicative code, no unrelated churn,
      no leftover debug, licence of any added code/dependency named.

## 3. Merger — merge decision

- [ ] Read the diff, not the title. Check §2 boxes are actually true
      in the code; spot-check the claim that carries the gain.
- [ ] Risk tier decides the bar: docs/tests/instrumentation may merge
      unmeasured; default-on behaviour change needs measured gain +
      correctness evidence; risky/unproven merges flag-off or not at all.
- [ ] No merge that makes the tree worse to maintain for a modelled
      gain: duplication, dead code, unnamed licence, unquarantined
      unsafe, or a second way to do an existing thing = send back.
- [ ] Dependency order, small before sprawling, formatting last;
      held drafts stay held; `[skip ci]`; never wait for or re-enable CI.
- [ ] After merging: verify head actually moved (`gh`), record in
      tracker/whiteboard — what landed, evidence label, flag state,
      next test. A merge nobody recorded didn't happen.
- [ ] If in doubt between merging and holding: hold the risky part,
      merge the safe part. Speed of merging never beats §4.

## 4. Eject / revert rule

Eject (flag off first if that instantly restores safety, else revert
the PR/tip as one commit) — no debate, no waiting for CI — when:
- wrong output, crash, data loss, or quality/size/RSS regression;
- kill criterion is met after landing, or the claimed gain does not
  reproduce / the path silently never fires on defaults;
- licence problem surfaces, or the code turns out duplicative/dead.
Then: record verdict + evidence in the tracker, tell the owner lane,
and re-land only with new evidence answering the eject reason.
Honouring a kill is a success: a killed hypothesis with a recorded
verdict is valuable work; zombie code kept "just in case" is junk.

## Paste-ready steer snippet

```text
QUALITY GATE (QUALITY-GATE.md) applies to every assignment/PR/merge.
No CI — this gate replaces it. Before assigning: tracker H-item,
regime+denominator, numeric kill criterion, prove-wrong test, licence
flagged, novelty-checked. Ready PR/tip states: user-value (who/regime/
whole-export gain/quality-size-memory cost/fires-on-defaults),
maintainability (net simpler, no dead/duplicative/junk code, unsafe
quarantined, revertable), evidence label measured/modelled/unmeasured,
kill-criterion result, tests/docs, build result or UNBUILT. Risky or
unproven = flag-off/opt-in with counted fallback, never silent.
Merger reads the diff, merges when good/done in dependency order
([skip ci], held drafts stay held), verifies head moved, records
verdict. Kill met / wrong output / regression / licence issue =
flag off or revert immediately, record verdict, re-land only with
new evidence. Faster-but-worse is a flagged trade-off, not a win.
```
