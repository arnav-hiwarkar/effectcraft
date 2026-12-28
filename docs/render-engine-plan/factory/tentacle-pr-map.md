# Tentacle PR map — #4301 render-engine references

Verified read-only via `gh` against `storytold/effectcraft` (and fork
`arnav-hiwarkar/effectcraft`) on 2026-12-28 ~19:18 IST. No code, comments,
or other GitHub writes. Source brief: `../issue-4301.md` (compiled
2026-11-30 at upstream main `3e98b237`, v0.26.0-era; its "open" claims are
superseded where noted below).

## Headlines

- **None of the 16 checked numbers is merged.** 11 are open PRs, 4 are
  closed-unmerged PRs, and 1 (#4311) is not a PR at all — it is an open
  issue.
- **The #4301 stack is one linear draft stack, all conflicting:**
  #4303 → #4305 → #4306 → #4307 → #4308 → #4309 → #4310 → #4312 → #4313 →
  #4314 → #4315, all by `matthewdonsemail-lab`, all based on `main`, all
  draft, all `CONFLICTING` vs current main. Diff sizes below are cumulative
  vs `main` (each PR's diff includes its predecessors; each adds ~1 commit,
  #4303 adds 2), so do not sum them.
- **The stack is broken in the middle and at the top:** #4305, #4313, #4314,
  #4315 were closed unmerged on 2026-12-25 (02:53 UTC) in Arnav's automated
  cleanup pass, while PRs stacked on/below them (#4306–#4310, #4312) remain
  open. Reviving any of it means restacking/rebasing, not just undrafting.
- Most of the stack has not moved since 2026-11-30 (exception: #4308
  updated 2026-12-21). Author's own note on the stack: on the Kinahan
  production project the measured cost is Classic 3D + WASM plug-ins, and
  99/113 precomp layers use Collapse Transformations, so the precomp cache
  in #4303 cannot apply to them; further work was paused pending S8.0
  measurement (#4311).
- **The four non-stack PRs are other contributors' work that #4301
  explicitly says not to reimplement:** #3339 (precomp memo), #4180 (camera
  once/frame), #4119 (wasmtime), #4135 (GPU ROI). All open, none merged;
  #4135 is the only `MERGEABLE` one of the 16. #4180 (updated 2026-12-27),
  #4119 and #4135 (updated 2026-12-26) are recently active; #3339 last
  updated 2026-12-07.

## PR-by-PR map

| PR | State (merged?) | Author / head branch | Size vs main (cum.) | What it does (#4301 spec) |
|---|---|---|---|---|
| [#4303](https://github.com/storytold/effectcraft/pull/4303) | OPEN, draft, conflicting, not merged; updated 2026-11-30 | matthewdonsemail-lab / `perf/render-speed-4301` @ `da9edf56` | +1548/−90, 14 files | Base of stack. S0 work counters; S1 128-bit memoised/content layer-cache keys (replacing per-frame `Debug`-format keys); S2 precomp cache + in-flight wait (builds on/supersedes #3339's per-frame memo); S6 bounded export memory (CPU frames admitted by estimated bytes instead of uncapped `par_iter`). Kinahan 30-frame before/after claimed byte-identical frames. |
| [#4305](https://github.com/storytold/effectcraft/pull/4305) | CLOSED unmerged 2026-12-25, draft, conflicting | matthewdonsemail-lab / `perf/hidden-layers-4301` @ `1e162262` | +1706/−93, 15 files | New (not an S-item): skip layers hidden under a full-frame opaque layer in CPU compositor (Porter & Duff). On Kinahan, covered FilmMatch layer ran ~13 s/frame unseen. Closed in cleanup: "Draft and conflicting, stacked on #4303; author says further render-speed work is paused; tracking stays in #4301." Dependents #4306+ still open on top of it. |
| [#4306](https://github.com/storytold/effectcraft/pull/4306) | OPEN, draft, conflicting, not merged; updated 2026-11-30 | matthewdonsemail-lab / `perf/effect-cache-4301` @ `5e46b94d` | +2004/−100, 19 files | S3: skip a WASM plug-in call whose inputs (instance/version, params, time, buffer geometry, pixel hashes) are unchanged; cache effect-stack prefixes so editing the last effect re-runs only it. Stacked on closed #4305. |
| [#4307](https://github.com/storytold/effectcraft/pull/4307) | OPEN, draft, conflicting, not merged; updated 2026-11-30 | matthewdonsemail-lab / `perf/cost-eviction-4301` @ `f67e5472` | +2052/−108, 19 files | S4: layer-cache eviction by cost-per-byte decayed by time unused (reuses global accountant's `memory::value` ranking), instead of plain LRU. |
| [#4308](https://github.com/storytold/effectcraft/pull/4308) | OPEN, draft, conflicting, not merged; updated 2026-12-21 | matthewdonsemail-lab / `perf/shared-buffers-4301` @ `e325b344` | +2102/−115, 19 files | S5 (part): copy-on-write buffers — mutate in place when unshared (`Renderer::owned`) in blend-space conversion, layer-style flattening, last-effect-from-kept-input; copy only when a cache/other render holds the buffer. |
| [#4309](https://github.com/storytold/effectcraft/pull/4309) | OPEN, draft, conflicting, not merged; updated 2026-11-30 | matthewdonsemail-lab / `perf/wasm-copies-4301` @ `7c245fcf` | +2143/−153, 20 files | S11 (copy part only): write/read WASM plug-in frames in place in linear memory — one ~33 MB allocation and two full-frame copies fewer per call. Runtime replacement itself is #4119, not this. |
| [#4310](https://github.com/storytold/effectcraft/pull/4310) | OPEN, draft, conflicting, not merged; updated 2026-11-30 | matthewdonsemail-lab / `perf/memory-governor-4301` @ `d8fb649a` | +2345/−159, 22 files | S6 (second half): plug-in instances (cap 2 idle), plug-in results, and decoded GOP windows brought under the global memory accountant/budget. |
| #4311 | **Not a PR** — OPEN issue, updated 2026-11-30 | matthewdonsemail-lab | — | "Classic 3D and collapsed precomps render speed (#4301 S8 expanded)". The expanded S8 spec (S8.0 measure one Kinahan frame first; S8.1 camera-once built on #4180; S8.A = #4314; plug-ins-in-3D points at #4309/#4119). Next step per #4301 was S8.0 measurement; stack paused until then. |
| [#4312](https://github.com/storytold/effectcraft/pull/4312) | OPEN, draft, conflicting, not merged; updated 2026-11-30 | matthewdonsemail-lab / `perf/memory-governor-rest-4301` @ `8fa1682e` | +2771/−182, 27 files | S6 (rest): animated GIF/WebP frames, expression `sampleImage` buffers, and roto mattes under the memory budget. GPU pools deliberately excluded (VRAM not budgeted by accountant). Topmost still-open PR of the stack. |
| [#4313](https://github.com/storytold/effectcraft/pull/4313) | CLOSED unmerged 2026-12-25, draft, conflicting | matthewdonsemail-lab / `perf/decode-shared-entry-4301` @ `0a738d33` | +2843/−183, 28 files | S10: one decoded cache entry per movie frame for plain (8-bit) and masked (float) use, instead of decoding twice. Closed in cleanup; had one failing media-reads test (possibly from #4305 hidden-layer skip, unconfirmed). |
| [#4314](https://github.com/storytold/effectcraft/pull/4314) | CLOSED unmerged 2026-12-25, draft, conflicting | matthewdonsemail-lab / `perf/adv3d-shadows-once-4301` @ `66c4b02e` | +3068/−184, 32 files | S8.A: build Advanced 3D shadow maps once across motion-blur samples instead of per sample. Does not touch camera (#4180). Closed in cleanup; its GPU tests crashed (access violation) on author's machine, unverified. |
| [#4315](https://github.com/storytold/effectcraft/pull/4315) | CLOSED unmerged 2026-12-25, draft, conflicting | matthewdonsemail-lab / `perf/gpu-walk-readbacks-4301` @ `51864bec` | +3189/−186, 35 files | S7: no GPU→CPU readback when canvas is still blank/shared-transparent; hidden-layer skip (#4305) also in GPU walker. Was top of stack. Closed in cleanup; GPU tests unverified (crashes on test machine). |
| [#3339](https://github.com/storytold/effectcraft/pull/3339) | OPEN, ready (not draft), conflicting, not merged; updated 2026-12-07 | squintdev / `fix/precomp-rendered-twice` @ `c4258792` | +225/−11, 6 files | Per-frame memo of nested-comp renders (fixes precomp half of #2275): same precomp used twice renders once per frame, keyed by comp/time/scale/project/inherited switches. #4301 S2/#4303 builds on or supersedes this. Reviewer noted possible memo misses (parallel 3D gather etc.). |
| [#4180](https://github.com/storytold/effectcraft/pull/4180) | OPEN, ready (not draft), conflicting, not merged; updated 2026-12-27 | nicolafalcier99 / `pr/4179-frame-memo` @ `983d02f7` | +1476/−11, 16 files | Expression-driven camera evaluated once per frame instead of per 3D layer/motion-blur sample (fixes #4179; claimed 3 → 24 fps first playback). S8.1 in #4311 is built on this, not a redo. Recently active (GPU-fixture test evidence posted 2026-12-23). |
| [#4119](https://github.com/storytold/effectcraft/pull/4119) | OPEN, draft, conflicting, not merged; updated 2026-12-26 | KOGGUA-EDIT / `plugin/wasmtime-and-multicore` @ `f82be3b8` | +891/−86, 11 files | Replace wasmi interpreter with wasmtime 48 (Cranelift JIT + SIMD, fuel budget, deterministic floats) for WASM effect plug-ins; opt-in multi-core tiled `ec_render_rows` (fixes #3206). FredApps posted a triage check-in 2026-12-26 (draft last substantively updated 2026-11-24). #4301 S11 must not start a second runtime change; #4309 is copy-removal only. |
| [#4135](https://github.com/storytold/effectcraft/pull/4135) | OPEN, ready (not draft), **MERGEABLE**, not merged; updated 2026-12-26 | KOGGUA-EDIT / `perf/roi-gpu-and-culling` @ `66ffd7b1` | +675/−81, 8 files | Native GPU ROI compositing (GPU walk previously declined ROI frames), 2D layer culling outside ROI, local effect-stack ROI cropping. #4301 leaves ROI to this PR. Only mergeable PR in this set. |

(#4304 was out of scope and is also not a PR: open issue "AE Plugin
Support".)

## Release vs fork map

| Ref | Head / tag | Date | Relation |
|---|---|---|---|
| Latest stable release | **v0.27.0** ("EffectCraft v0.27.0", Latest), tag commit `f34b176a` | published 2026-12-20T14:17:33Z | Upstream `main` is **839 ahead / 17 behind** the tag (diverged; merge-base `fac86c57`, the 2026-12-21 nightly commit) — i.e. the release carries commits not on main, so main is not a simple descendant of v0.27.0. No v0.27.1/v0.28 stable exists yet. |
| Latest nightly (pre-release) | `v0.27.0-nightly.20261228.52219119362.1.gb2af70654a77` | published 2026-12-28T05:30:44Z | Nightly tracks main: its embedded commit `b2af7065` **is** current upstream main head. Previous nightlies 2026-12-26 (`7433b23e`), 2026-12-25 (`e04ffd4d`); a few draft nightlies sit unpublished. |
| Upstream main | `b2af70654a77` — "Merge pull request #5810 from dotCooCoo/chore/craft-mesh-ops" | commit 2026-12-28T02:46:00Z | — |
| Fork branch `arnav-hiwarkar/effectcraft` `10wh/all` | `be9eac266aef` — "Merge 10wh/refill-vt-quality-run-r0056 into 10wh/all [skip ci]" | commit 2026-12-27T21:43:47Z (2026-12-28 03:13 IST) | **3,152 ahead / 4 behind** upstream main (diverged; merge-base `4d57c38a`, 2026-12-26). Vs v0.27.0 tag: 3,987 ahead / 17 behind. |

Implications for the factory:

- Anything measured on `10wh/all` is ~3.1k commits of fork work past a
  2026-12-26 main base, and 4 upstream-main commits behind; it is neither
  v0.27.0 nor current main/nightly. State the base explicitly in any
  before/after claim.
- The #4301 stack was cut from 2026-11-30 main (`3e98b237`, v0.26.0-era)
  and every PR in it now conflicts with main; none of it is in v0.27.0,
  the nightlies, or (by construction) main. Whether any equivalent fix
  landed upstream by another route was not checked here — that needs a
  code-level check, not PR state.
- The four external PRs (#3339/#4180/#4119/#4135) are likewise unmerged, so
  their fixes are in no release either; #4135 is closest (mergeable,
  non-draft), #4180 is active but conflicting.
