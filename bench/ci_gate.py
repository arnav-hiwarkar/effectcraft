"""Cold process regression screen using the fork's pinned census and verifier."""
import os
import statistics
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
ORIGINAL = {
    "demo": "demo", "title": "text", "cards": "sparse", "moving": "motion",
    "grid": "nested", "footage": "decode+audio", "fractal": "heavy/noise",
    "three": "heavy/3d", "mattes": "heavy/mattes", "mblur": "heavy/motion-blur",
    "moving4k": "4k/motion", "cards4k": "4k/sparse", "alpha": "rgba/png",
    "deep": "10-bit/hevc", "odd": "odd/cropped-420",
}
# The fork's pinned generator also has these projects, outside its default
# census. The producer, verifier and reducer share corpus.FRAMES by reference.
# Register once at this entry point so all three enforce the same expanded plan.
EXTRA = {
    "zoom": (90, "nested/zoom"),
    "zoom4k": (30, "4k/nested-zoom"),
    "titlemb": (180, "text/motion-blur"),
    "title4k": (180, "4k/text"),
    "movinglong": (300, "motion/long"),
}
require(list(ORIGINAL) == list(FRAMES) == census.CORPUS and not EXTRA.keys() & FRAMES.keys(),
        "unexpected pinned corpus")
FRAMES.update({name: frames for name, (frames, _) in EXTRA.items()})
REGIMES = ORIGINAL | {name: regime for name, (_, regime) in EXTRA.items()}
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
    # Compare the three base-first and two candidate-first pairs separately.
    # A large gain in just one order is suspect even when it wins the median.
    scores["ns"]["by_first"] = {
        side: statistics.median(pair["base"]["ns"] / pair["plain"]["ns"]
                                for pair in rows if next(iter(pair)) == side)
        for side in census.SIDES
    }
    scores["ns"]["tenfold_pairs"] = sum(pair["base"]["ns"] >= 10 * pair["plain"]["ns"]
                                        for pair in rows)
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
    decoded = {receipt["decoded"] for receipt in data["checks"].values()}
    output = ("identical bytes" if len(data["checks"]) == 1 else
              "identical decode" if len(decoded) == 1 else "different decode")
    return dict(regime=REGIMES[scene], output=output, **scores), holds


def original_summary(scenes, metric):
    # Preserve the comparison with historical runs even as coverage grows.
    ratios = {name: scenes[name][metric]["ratio"] for name in ORIGINAL}
    worst = min(ratios, key=ratios.get)
    return dict(geomean=statistics.geometric_mean(ratios.values()), worst=worst,
                worst_ratio=ratios[worst], worst_regression_pct=max(0, 100 * (1 / ratios[worst] - 1)))


def summary(report):
    lines = [f"## Fresh-process CPU export · {report['status']}",
             "Five alternating pairs per scene, disk cache off. Ratios above 1 favour the candidate.",
             "", "| Scene | Regime | Base s | Head s | Wall × | Peak RSS × | Output | Verdict |",
             "|---|---|---:|---:|---:|---:|---|---|"]
    for name, regime in REGIMES.items():
        if name in report["errors"]:
            lines.append(f"| {name} | {regime} | — | — | — | — | — | INCOMPLETE |")
            continue
        scene = report["scenes"][name]
        wall = scene["ns"]
        status = "HOLD" if name in report["held"] else "PASS"
        lines.append(f"| {name} | {regime} | {wall['base']/1e9:.3f} | {wall['head']/1e9:.3f} | "
                     f"{wall['ratio']:.4f} | {scene['kib']['ratio']:.4f} | {scene['output']} | {status} |")
    if report["errors"]:
        lines.append("\nIncomplete corpus. Aggregate scores withheld.")
    else:
        lines += ["", "| Coverage including holds | Metric | Geomean × | Worst scene | Worst × |",
                  "|---|---|---:|---|---:|"]
        for key, coverage in (("original_including_held", "Original 15"), ("including_held", "All scenes")):
            for metric, label in (("ns", "Wall"), ("kib", "Peak RSS")):
                s = report[key][metric]
                lines.append(f"| {coverage} | {label} | {s['geomean']:.4f} | "
                             f"{s['worst']} | {s['worst_ratio']:.4f} |")
        leads = ", ".join(report["tenfold_scenes"]) or "none"
        lines.append(f"\nPassing scenes at least 10× faster in every pair — {leads}.")
    return "\n".join(lines) + "\n"


def run():
    require(list(REGIMES) == list(FRAMES) and census.REPS == 5, "wrong census matrix")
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
        report["original_including_held"] = {key: original_summary(scenes, key) for key in LIMITS}
        report["tenfold_scenes"] = [name for name, scene in scenes.items()
                                    if name not in held and scene["ns"]["tenfold_pairs"] == census.REPS]
    census.save("gate", report)
    markdown = summary(report)
    (census.REPORT / "summary.md").write_text(markdown, encoding="utf-8")
    print(markdown, flush=True)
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
