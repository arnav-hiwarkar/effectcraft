"""Cold process regression screen using the fork's pinned census and verifier."""
import argparse
import math
import os
import statistics
import sys
import tempfile
import traceback
from pathlib import Path
from types import SimpleNamespace

import expression_scenes
import paired_launches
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
PREVIOUS = list(ORIGINAL) + list(EXTRA)
BEFORE_MATTES = PREVIOUS + list(expression_scenes.EXPRESSION_SCENES)
BEFORE_ADJUSTMENTS = BEFORE_MATTES + list(expression_scenes.MATTE_SCENES)
require(list(ORIGINAL) == list(FRAMES) == census.CORPUS and not EXTRA.keys() & FRAMES.keys()
        and expression_scenes.SCENES.keys().isdisjoint(PREVIOUS),
        "unexpected pinned corpus")
EXTRA.update(expression_scenes.SCENES)
FRAMES.update({name: frames for name, (frames, _) in EXTRA.items()})
REGIMES = ORIGINAL | {name: regime for name, (_, regime) in EXTRA.items()}
# Candidate increase in percent. Speed ratios emitted by corpus.py are base/head.
LIMITS = {"ns": 10, "kib": 20}


def with_cpu_usage(export):
    # Linux CI runs one export subprocess tree at a time. The pinned driver
    # waits for /usr/bin/time and the CLI here. Input generation, decoding
    # and comparisons run outside this call and must not count against it.
    import resource

    def measure(plan, root, side):
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        row = export(plan, root, side)
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        user = after.ru_utime - before.ru_utime
        system = after.ru_stime - before.ru_stime
        row["child_cpu_ns"] = round((user + system) * 1e9)
        return row

    return measure


def cpu_cost(rows):
    # A missing process counter is unknown, never evidence of a free export.
    if not rows or any(row.get("child_cpu_ns", 0) <= 0 for pair in rows for row in pair.values()):
        return None
    cost = {}
    for side in census.SIDES:
        arm = [pair[side] for pair in rows]
        cost[side] = dict(
            ms_per_frame=statistics.median(row["child_cpu_ns"] / row["timing"]["frames"] / 1e6 for row in arm),
            cores=statistics.median(row["child_cpu_ns"] / row["ns"] for row in arm))
    cost["ratio"] = statistics.median(pair["base"]["child_cpu_ns"] / pair["plain"]["child_cpu_ns"] for pair in rows)
    return cost


def hold_environment(side):
    require(side in census.SIDES, "unknown hold comparison arm")
    # The CPU sink prevents card reuse. Keep it and the umbrella switch off
    # on both arms even on a host with experiments enabled by default.
    enabled = "1" if side == "plain" else "0"
    return {"EFFECTCRAFT_TESSERA": "0", "EFFECTCRAFT_TESSERA_SINK": "0",
            "EFFECTCRAFT_TESSERA_HOLDS": enabled, "EFFECTCRAFT_TESSERA_CARD_HOLDS": enabled}


def with_switches(export, environment):
    # The pinned producer runs each arm synchronously in a fresh process.
    # Scope switches to that call, outside the timer and away from generation.
    def measure(plan, root, side):
        flags = environment(side)
        previous = {key: os.environ.get(key) for key in flags}
        try:
            os.environ.update(flags)
            row = export(plan, root, side)
            row["switches"] = flags
            return row
        finally:
            for key, value in previous.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value
    return measure


def elimination_model(rows):
    """Conditional limits for future work on the candidate, never a pass criterion.

    Keep the time outside the job and the other stage durations fixed. They can
    overlap completely inside the job. Reject missing or non-wall-clock timers
    instead of dropping a slow pair or interpreting an untimed stage as free.
    """
    trials = {"remove_render": [], "remove_encode": [], "remove_both": []}
    for pair in rows:
        row = pair["plain"]
        timing = row["timing"]
        elapsed = row["ns"] / 1e9
        job, render, encode = (timing.get(k) for k in ("wall_seconds", "render_seconds", "encode_seconds"))
        audio, write = (timing.get(k, 0) for k in ("audio_seconds", "write_seconds"))
        if (timing.get("encode_write_seconds") is not None or
                any(type(v) not in (float, int) or not math.isfinite(v) or v < 0
                    for v in (elapsed, job, render, encode, audio, write)) or
                not 0 < max(render, encode, audio, write) <= job <= elapsed):
            return None
        outside = elapsed - job
        for key, retained in (("remove_render", encode), ("remove_encode", render), ("remove_both", 0)):
            floor = outside + max(retained, audio, write)
            if floor <= 0:
                return None
            trials[key].append(elapsed / floor)
    return {k: statistics.median(values) for k, values in trials.items()} if rows else None


def evaluate(scene, data, holds_profile=False):
    issues = []
    # Reuse the offline validator for source, decode, plan, order, per-arm
    # telemetry, duplicate trials, cache, fallback and output stability checks.
    score_scene(scene, data, False, issues)
    if scene in expression_scenes.SCENES:
        for receipt in data["checks"].values():
            expression_scenes.verify_receipt(receipt)
    # Replace only the old zero-tolerance timing diagnostics. All other
    # observations, including new ones from the verifier, remain blocking.
    legacy = {"elapsed regression", "plain/ns regression", "plain/kib regression"}
    holds = [issue for issue in issues if issue not in legacy]
    return compare(data, REGIMES[scene], holds, hold_environment if holds_profile else None)


def compare(data, regime, holds, environment):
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
        for side, row in pair.items():
            if environment:
                require(row["switches"] == environment(side), "wrong comparison switches")
            timing = row["timing"]
            # The export job is timed inside the CLI, itself inside the process timer.
            if "wall_seconds" in timing:
                job = timing["wall_seconds"]
                require(type(job) in (int, float) and 0 < job <= row["ns"] / 1e9,
                        f"{side} job wall time outside process interval")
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
    return dict(regime=regime, output=output, cpu=cpu_cost(rows), elimination=elimination_model(rows), **scores), holds


def subset_summary(scenes, metric, names):
    # Preserve the comparison with historical runs even as coverage grows.
    ratios = {name: scenes[name][metric]["ratio"] for name in names}
    worst = min(ratios, key=ratios.get)
    return dict(geomean=statistics.geometric_mean(ratios.values()), worst=worst,
                worst_ratio=ratios[worst], worst_regression_pct=max(0, 100 * (1 / ratios[worst] - 1)))


def rig_cost(scenes, held, decodes):
    # Compare the two ways to drive the same pictures within each build.
    # These jobs ran sequentially, so use whole-scene medians, not pairs.
    rig, keyed = "rig", "rigkeys"
    if rig in held or keyed in held:
        return {"withheld": "one or both rig scenes held"}
    if decodes[rig] != decodes[keyed]:
        return {"withheld": "slider and keyframe movies decode differently"}
    return {side: scenes[rig]["ns"][side] / scenes[keyed]["ns"][side] for side in ("base", "head")}


def matte_cost(scenes, held, decodes):
    # Within each blur setting the keyed tile and masked fill must decode
    # alike. Between settings the moving edges must actually change.
    pairs = (("rigmatte", "rigsharp"), ("rigmattemb", "rigkeys"))
    for masked, direct in pairs:
        if masked in held or direct in held:
            return {"withheld": "a matte or control scene held"}
        if decodes[masked] != decodes[direct]:
            return {"withheld": f"{masked} differs from {direct} after decode"}
    if decodes["rigkeys"] == decodes["rigsharp"]:
        return {"withheld": "motion blur did not change the decoded movie"}
    result = {}
    for side in ("base", "head"):
        sharp, blurred, matte, both = (scenes[name]["ns"][side] for name in
                                      ("rigsharp", "rigkeys", "rigmatte", "rigmattemb"))
        result[side] = dict(matte_over_sharp=matte / sharp, matte_blur_over_blur=both / blurred,
                            combined_over_sharp=both / sharp, over_fivefold=both > 5 * sharp)
    return result


def adjustment_cost(scenes, held, decodes):
    # Require a single stable decode shared by all three adjustment projects.
    # The ungraded rig is only a cost reference and must look different.
    names = ("rigsharp", "rigsmall", "rigmasked", "rigunion")
    if any(name in held for name in names):
        return {"withheld": "an adjustment or its control was held"}
    if any(len(decodes[name]) != 1 for name in names):
        return {"withheld": "unstable adjustment or control decode"}
    if not decodes["rigsmall"] == decodes["rigmasked"] == decodes["rigunion"]:
        return {"withheld": "adjustment movies decode differently"}
    if decodes["rigunion"] == decodes["rigsharp"]:
        return {"withheld": "adjustments did not change the decoded movie"}
    result = {}
    for side in ("base", "head"):
        sharp, small, masked, union = (scenes[name]["ns"][side] for name in names)
        result[side] = dict(small_over_sharp=small / sharp, masked_over_sharp=masked / sharp,
                            union_over_sharp=union / sharp, masked_over_union=masked / union,
                            tenfold_batching=masked >= 10 * union)
    return result


def picture_costs(scenes, held, decodes):
    # Run every comparison against the original scene holds before propagating
    # failures. A broken matte should not hide an independent adjustment issue.
    costs = {}
    failures = {}
    for key, compute, names in (
        ("slider_over_keyed", rig_cost, ("rig", "rigkeys")),
        ("matte_cost", matte_cost, ("rigmatte", "rigsharp", "rigmattemb", "rigkeys")),
        ("adjustment_cost", adjustment_cost, ("rigsharp", *expression_scenes.ADJUSTMENTS)),
    ):
        cost = costs[key] = compute(scenes, held, decodes)
        if "withheld" in cost and not any(name in held for name in names):
            for name in names:
                failures.setdefault(name, []).append(cost["withheld"])
    return costs, failures


def summary(report):
    lines = [f"## Fresh-process CPU export · {report['comparison']} · {report['status']}",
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
    cpu = [(name, scene["cpu"]) for name, scene in report["scenes"].items() if scene.get("cpu")]
    if cpu:
        lines += ["", "### CPU work per export process",
                  "Median user plus system CPU, including startup and the timing wrapper. "
                  "Cores are CPU time divided by elapsed time for each trial. "
                  "Diagnostics include held scenes and exclude independent decoding.",
                  "", "| Scene | Base CPU ms/frame | Head CPU ms/frame | Base cores | Head cores | Paired CPU × |",
                  "|---|---:|---:|---:|---:|---:|"]
        for name, work in cpu:
            left, right = work["base"], work["plain"]
            lines.append(f"| {name} | {left['ms_per_frame']:.3f} | {right['ms_per_frame']:.3f} | "
                         f"{left['cores']:.2f} | {right['cores']:.2f} | {work['ratio']:.3f} |")
    if report["errors"]:
        lines.append("\nIncomplete corpus. Aggregate scores withheld.")
    else:
        lines += ["", "| Coverage including holds | Metric | Geomean × | Worst scene | Worst × |",
                  "|---|---|---:|---|---:|"]
        for key, coverage in (("original_including_held", "Original 15"),
                              ("previous_including_held", "Previous 20"),
                              ("before_mattes_including_held", "Previous 23"),
                              ("before_adjustments_including_held", "Previous 26"), ("including_held", "All scenes")):
            for metric, label in (("ns", "Wall"), ("kib", "Peak RSS")):
                s = report[key][metric]
                lines.append(f"| {coverage} | {label} | {s['geomean']:.4f} | "
                             f"{s['worst']} | {s['worst_ratio']:.4f} |")
        leads = ", ".join(report["tenfold_scenes"]) or "none"
        lines.append(f"\nPassing scenes at least 10× faster in every pair — {leads}.")
        cost = report["slider_over_keyed"]
        if "withheld" in cost:
            lines.append(f"\nRig comparison withheld because {cost['withheld']}.")
        else:
            lines.append(f"\nSlider / keyed wall time for matching decoded motion — base {cost['base']:.3f}×, "
                         f"head {cost['head']:.3f}×. These are ratios of separate scene medians.")
        matte = report["matte_cost"]
        if "withheld" in matte:
            lines.append(f"\nMatte comparison withheld because {matte['withheld']}.")
        else:
            lines += ["", "Matte cost from separate wall medians. Above 1 means slower. "
                      "Only the combined column compares different pictures.",
                      "", "| Build | Matte / plain | Blurred matte / blurred plain | Combined / sharp plain |",
                      "|---|---:|---:|---:|"]
            for side, cost in matte.items():
                flag = " (over 5×)" if cost["over_fivefold"] else ""
                lines.append(f"| {side} | {cost['matte_over_sharp']:.3f}× | {cost['matte_blur_over_blur']:.3f}× | "
                             f"{cost['combined_over_sharp']:.3f}×{flag} |")
        adjustment = report["adjustment_cost"]
        if "withheld" in adjustment:
            lines.append(f"\nAdjustment comparison withheld because {adjustment['withheld']}.")
        else:
            lines += ["", "Adjustment cost from separate wall medians. Above 1 means slower. "
                      "The plain rig has no inversion. The last column compares identical decoded movies.",
                      "", "| Build | Small / plain | Masked / plain | Union / plain | Five masked passes / one |",
                      "|---|---:|---:|---:|---:|"]
            for side, cost in adjustment.items():
                lines.append(f"| {side} | {cost['small_over_sharp']:.3f}× | {cost['masked_over_sharp']:.3f}× | "
                             f"{cost['union_over_sharp']:.3f}× | {cost['masked_over_union']:.3f}× |")
        limits = [(name, data.get("elimination")) for name, data in report["scenes"].items()]
        if any(model for _, model in limits):
            lines += ["", "### Conditional speed limits on the candidate",
                      "Model only, including held rows. Each trial keeps process overhead and remaining "
                      "stage durations fixed, allows perfect overlap within the job, and removes the named "
                      "work entirely. Values are medians. Missing or inconsistent stage timing gives a dash.",
                      "", "| Scene | Remove render | Remove encode | Remove both |",
                      "|---|---:|---:|---:|"]
            for name, model in limits:
                cells = [f"{model[key]:.2f}×" if model else "—"
                         for key in ("remove_render", "remove_encode", "remove_both")]
                lines.append(f"| {name} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def run(holds_profile=False, codec_profile=False, *, comparison_label=None):
    require(list(REGIMES) == list(FRAMES) and census.REPS == 5, "wrong census matrix")
    attempt = paired_launches.new_attempt()
    scenes, held, errors, sources, decodes = {}, {}, {}, set(), {}
    for scene in FRAMES:
        try:
            # Only consume final rows from a successful invocation in this run.
            # A partial file may exist if the exporter or input recheck failed.
            original = census.export
            try:
                census.export = paired_launches.record(with_cpu_usage(original), attempt, scene)
                census.run_scene(scene)
            finally:
                census.export = original
            data = read(census.REPORT / f"{scene}.json")
            paired_launches.validate(data["rows"], attempt, scene, census.REPS)
            result, issues = evaluate(scene, data, holds_profile)
            if scene in expression_scenes.RIGS:
                decodes[scene] = {check["decoded"] for check in data["checks"].values()}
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
    costs = {}
    if not errors:
        costs, failures = picture_costs(scenes, held, decodes)
        held.update(failures)
    status = "INCOMPLETE" if errors else "HOLD" if held else "PASS"
    report = dict(status=status, attempt=attempt, mode="fresh-process CPU, disk cache off",
                  comparison=comparison_label or (
                      "same head, stock vs patched craft-video" if codec_profile else
                      "same head, exact and card holds off/on" if holds_profile else "base/head"),
                  max_increase_pct=LIMITS, ratio="median paired base/candidate",
                  scenes=scenes, held=held, errors=errors)
    if not errors:
        report.update(costs)
        report["including_held"] = {key: aggregate(scenes, key) for key in LIMITS}
        report["original_including_held"] = {key: subset_summary(scenes, key, ORIGINAL) for key in LIMITS}
        report["previous_including_held"] = {key: subset_summary(scenes, key, PREVIOUS) for key in LIMITS}
        report["before_mattes_including_held"] = {key: subset_summary(scenes, key, BEFORE_MATTES) for key in LIMITS}
        report["before_adjustments_including_held"] = {
            key: subset_summary(scenes, key, BEFORE_ADJUSTMENTS) for key in LIMITS
        }
        report["tenfold_scenes"] = [name for name, scene in scenes.items()
                                    if name not in held and scene["ns"]["tenfold_pairs"] == census.REPS]
    census.save("gate", report)
    markdown = summary(report)
    (census.REPORT / "summary.md").write_text(markdown, encoding="utf-8")
    print(markdown, flush=True)
    print(status, held, errors, flush=True)
    return 2 if errors else 1 if held else 0


def verify_codec(receipt, revision, stock, patched):
    from build_patched_cli import DIGEST, PIN
    require(receipt.get("compiled") is True and receipt.get("head") == revision and
            receipt.get("codec_rev") == PIN and receipt.get("patch_sha256") == DIGEST,
            "stale or missing patched encoder receipt")
    require(receipt.get("cli_sha256") == patched and patched != stock,
            "patched executable missing, identical to stock, or swapped")


def prepare_run(profile=None, environment=None):
    if profile:
        census.REPORT = Path("report") / profile
    census.REPORT.mkdir()
    run_id = f"{os.environ['GITHUB_RUN_ID']}.{os.environ['GITHUB_RUN_ATTEMPT']}"
    manifest = dict(run=run_id, gate=Path("bench/gate.rev").read_text().strip(),
                    generator=os.environ["GENERATOR"], census=os.environ["CENSUS"])
    for side, binary, ref in (("base", census.BASE, "BASE_SHA"), ("head", census.HEAD, "GITHUB_SHA")):
        prefix = Path("dist") / ("head" if profile else side)
        if profile:
            ref = "GITHUB_SHA"
        require(prefix.with_suffix(".rev").read_text().strip() == os.environ[ref], "wrong revision")
        require(prefix.with_suffix(".run").read_text().strip() == run_id, "mixed build attempts")
        # The workflow verifies the build outputs before creating the CLI
        # links. Bind each actual invocation to the corresponding receipt.
        patched = profile == "codec" and side == "head"
        expected = Path("dist/codec/effectcraft-cli") if patched else prefix
        require(binary.samefile(expected), f"wrong {side} binary")
        digest = census.sha(binary)
        if not patched:
            require(prefix.with_suffix(".sha256").read_text().split()[:1] == [digest], f"{side} stock digest changed")
        manifest[side] = dict(revision=os.environ[ref], sha256=digest)
        if environment:
            manifest[side]["switches"] = environment("base" if side == "base" else "plain")
    if not profile:
        require(not census.BASE.samefile(census.HEAD), "base and head builds are the same file")
    elif profile == "codec":
        from build_patched_cli import PATCH, DIGEST
        receipt = read(Path("dist/codec/receipt.json"))
        require(receipt.get("patches") == [{"name": PATCH.name, "sha256": DIGEST}],
                "expected only the single codec patch")
        require(receipt.get("attempt") == run_id, "mixed codec build attempts")
        verify_codec(receipt, os.environ["GITHUB_SHA"], manifest["base"]["sha256"], manifest["head"]["sha256"])
        manifest["codec_experiment"] = receipt
    for binary in (census.BASE, census.HEAD):
        census.invoke(binary, "--help")
    if environment:
        census.export = with_switches(census.export, environment)
    census.save("manifest", manifest)


def run_corpus(holds_profile=False, codec_profile=False, *, comparison_label=None):
    # Validate custom commands against the actual generator binary before the
    # first timed pair. Never seed the measured project directory or reuse a
    # preflight project in place of the pinned producer's own generation.
    with tempfile.TemporaryDirectory() as tmp:
        scratch = SimpleNamespace(PROJ=Path(tmp), BASE=census.BASE, invoke=census.invoke)
        for scene in expression_scenes.SCENES:
            try:
                expression_scenes.generate(scratch, scene)
            except Exception as exc:
                traceback.print_exc()
                census.save("preflight", dict(status="INCOMPLETE", scene=scene, error=str(exc)))
                message = f"INCOMPLETE — project generation failed for {scene} before timing."
                (census.REPORT / "summary.md").write_text(message + "\n", encoding="utf-8")
                print(message, flush=True)
                return 2
    expression_scenes.install(census)
    return run(holds_profile, codec_profile, comparison_label=comparison_label)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--holds", action="store_true", help="compare one head binary with holds off and on")
    mode.add_argument("--codec", action="store_true", help="compare stock and patched CLIs at one head")
    args = parser.parse_args()
    if args.codec:
        prepare_run("codec")
    elif args.holds:
        prepare_run("holds", hold_environment)
    else:
        prepare_run()
    return run_corpus(args.holds, args.codec)


if __name__ == "__main__":
    raise SystemExit(main())
