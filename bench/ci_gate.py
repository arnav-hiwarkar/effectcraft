"""Cold process regression screen using the fork's pinned census and verifier."""
import os
import sys
import traceback
from pathlib import Path

from corpus import FRAMES, aggregate, comparison
from corpus_report import read, require, score_scene


def load_census():
    # The pinned generator reads argv[1] even when imported by repeat.py.
    # Keep its CLI arguments local to the import, including on a no-arg run.
    args = sys.argv
    try:
        sys.argv = ["gen.py", str(Path(os.environ["BENCH"]) / "cli-base")]
        import census
        return census
    finally:
        sys.argv = args


census = load_census()
REGIMES = {
    "demo": "demo", "title": "text", "cards": "sparse", "moving": "motion",
    "grid": "nested", "footage": "decode+audio", "fractal": "heavy/noise",
    "three": "heavy/3d", "mattes": "heavy/mattes", "mblur": "heavy/motion-blur",
    "moving4k": "4k/motion", "cards4k": "4k/sparse", "alpha": "rgba/png",
    "deep": "10-bit/hevc", "odd": "odd/cropped-420",
}
# Candidate increase in percent. Speed ratios emitted by corpus.py are base/head.
LIMITS = {"ns": 10, "kib": 20}


def evaluate(scene, data):
    issues = []
    # Reuse the offline validator for source, decode, plan, order, per-arm
    # telemetry, duplicate trials, cache, fallback and output stability checks.
    score_scene(scene, data, False, issues)
    # Replace only the old zero-tolerance timing diagnostics. All other
    # observations, including new ones from the verifier, remain blocking.
    legacy = {"elapsed regression", "plain/ns regression", "plain/kib regression"}
    holds = [issue for issue in issues if issue not in legacy]
    rows = data["rows"]
    scores = comparison(rows, paired=True)
    for pair in rows:
        for row in pair.values():
            timing = row["timing"]
            require(timing["renderer"].startswith("Software Rendering"), "expected CPU renderer")
            require("built-in software encoder (not a hardware encoder)" in timing["encoder"],
                    "unexpected encoder or hardware fallback")
    for metric, limit in LIMITS.items():
        # With five pairs a strict majority over budget is exactly a paired
        # median over budget. Compare integers to keep the boundary inclusive.
        over = sum(pair["plain"][metric] * 100 > pair["base"][metric] * (100 + limit)
                   for pair in rows)
        scores[metric]["pairs_over_limit"] = over
        if over > len(rows) // 2:
            holds.append(f"{metric} regression over {limit}% in {over}/{len(rows)} pairs")
    return dict(regime=REGIMES[scene], **scores), holds


def run():
    require(REGIMES.keys() == FRAMES.keys() and list(FRAMES) == census.CORPUS
            and census.REPS == 5, "wrong census matrix")
    scenes, held, errors, sources = {}, {}, {}, set()
    for scene in FRAMES:
        try:
            # Only consume final rows from a successful invocation in this run.
            # A partial file may exist if the exporter or input recheck failed.
            census.run_scene(scene)
            data = read(census.REPORT / f"{scene}.json")
            result, issues = evaluate(scene, data)
            source = data["sources"][scene + ".ecproj"]
            require(source not in sources, "duplicate project across scenes")
            sources.add(source)
            scenes[scene] = result
            if issues:
                held[scene] = issues
            print(scene, result, issues, flush=True)
        except Exception as exc:
            traceback.print_exc()
            errors[scene] = f"{type(exc).__name__}: {exc}"
    status = "INCOMPLETE" if errors else "HOLD" if held else "PASS"
    report = dict(status=status, mode="fresh-process CPU, disk cache off",
                  max_increase_pct=LIMITS, ratio="median paired base/candidate",
                  scenes=scenes, held=held, errors=errors)
    if not errors:
        report["including_held"] = {key: aggregate(scenes, key) for key in LIMITS}
    census.save("gate", report)
    print(status, held, errors, flush=True)
    return 2 if errors else 1 if held else 0


def main():
    census.REPORT.mkdir()
    run_id = f"{os.environ['GITHUB_RUN_ID']}.{os.environ['GITHUB_RUN_ATTEMPT']}"
    manifest = dict(run=run_id, gate=Path("bench/gate.rev").read_text().strip(),
                    generator=os.environ["GENERATOR"], census=os.environ["CENSUS"])
    for side, binary, ref in (("base", census.BASE, "BASE_SHA"), ("head", census.HEAD, "GITHUB_SHA")):
        prefix = Path("dist") / side
        require(prefix.with_suffix(".rev").read_text().strip() == os.environ[ref], "wrong revision")
        require(prefix.with_suffix(".run").read_text().strip() == run_id, "mixed build attempts")
        manifest[side] = dict(revision=os.environ[ref], sha256=census.sha(binary))
        census.invoke(binary, "--help")
    census.save("manifest", manifest)
    return run()


if __name__ == "__main__":
    raise SystemExit(main())
