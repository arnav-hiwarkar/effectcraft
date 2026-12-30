"""Supplement the pinned fork matrix with five ABBA blocks per HEVC scene."""
import argparse
import json
import os
from pathlib import Path
import statistics
import tempfile

import paired_launches

# Alpha remains a refusal / PNG control in the original matrix.
SCENES = ("demo", "title", "cards", "moving", "grid", "footage", "fractal", "three",
          "mattes", "mblur", "moving4k", "cards4k", "deep", "odd", "zoom")
SIDES = ("base", "head")


def decision(results, attempt):
    if set(results) != set(SCENES):
        raise ValueError("incomplete HEVC corpus")
    holds = {}
    ratios = {}
    for scene, result in results.items():
        rows = result["rows"]
        paired_launches.validate(rows, attempt, scene, 10)
        issues = list(result["issues"])
        for pair in rows:
            for row in pair.values():
                if min(row["ns"], row["kib"]) <= 0 or row["cache"] or row["timing"].get("gpu_fallback_frames"):
                    raise ValueError("invalid measurement or unexpected fallback/cache")
        if len({r["digest"] for pair in rows for r in pair.values()}) != 1:
            issues.append("changed bytes require independent matched-quality review")
        if issues:
            holds[scene] = issues
            continue
        # Each block samples both orders. Do not let one very short trial
        # disproportionately weight the block by averaging reciprocal ratios.
        ratios[scene] = statistics.median(
            sum(r["base"]["ns"] for r in rows[i:i+2]) / sum(r["plain"]["ns"] for r in rows[i:i+2])
            for i in range(0, len(rows), 2)
        )
    if holds:
        return dict(status="HOLD", held=holds)
    worst = min(ratios, key=ratios.get)
    mean = statistics.geometric_mean(ratios.values())
    status = "KILL" if mean < 1.5 else "HOLD" if ratios[worst] < 1 / 1.05 else "PASS"
    return dict(status=status, geomean=mean, ratios=ratios, worst=worst,
                worst_regression_pct=max(0, 100 * (1 / ratios[worst] - 1)))


def measure(gate, scene, plan, sources, root, attempt):
    census = gate.census
    rows, checks = [], {}
    export = paired_launches.record(gate.with_cpu_usage(census.export), attempt, scene)
    for order in (census.SIDES, census.SIDES[::-1]) * 5:
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            work = Path(tmp)
            pair = {side: export(plan, work, side) for side in order}
            rows.append(pair)
            for side, row in pair.items():
                if row["digest"] not in checks:
                    checks[row["digest"]] = census.check_output(plan, work / side)
            if census.inputs() != sources:
                raise ValueError("source changed during run")
    data = dict(plan=plan, sources=sources, rows=rows, checks=checks)
    data["scores"], data["issues"] = gate.compare(data, gate.REGIMES[scene], [], None)
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revision", choices=SIDES)
    args = parser.parse_args()
    if os.environ.get("GITHUB_REPOSITORY") != "arnav-hiwarkar/effectcraft" or os.environ.get("GITHUB_ACTIONS") != "true":
        parser.error("requires the fork matrix artifacts on Actions")
    root = Path("matrix").resolve() / ("hevc-" + args.revision)
    root.mkdir(parents=True)
    os.environ["BENCH"] = str(root)
    for key in list(os.environ):
        if key.startswith("EFFECTCRAFT_"):
            del os.environ[key]
    import ci_gate as gate
    from codec_matrix import inputs

    revisions = dict(base=os.environ["BASE_SHA"], head=os.environ["GITHUB_SHA"])
    run = os.environ["GITHUB_RUN_ID"] + "." + os.environ["GITHUB_RUN_ATTEMPT"]
    dist = Path("dist").resolve()
    arms = inputs(dist, revisions, run)
    census = gate.census
    stock = dist / args.revision
    patched = dist / (args.revision + "-stack") / "effectcraft-cli"
    census.BASE.symlink_to(stock)
    census.HEAD.symlink_to(patched)
    census.REPORT = Path("report") / root.name
    census.REPORT.mkdir(parents=True)
    attempt = paired_launches.new_attempt()
    census.save("manifest", dict(run=run, attempt=attempt, arms=arms, revision=args.revision, scenes=SCENES,
                                 gate=Path("bench/gate.rev").read_text().strip(),
                                 generator=os.environ["GENERATOR"], census=os.environ["CENSUS"]))
    results = {}
    for scene in SCENES:
        plan = census.plan_for(scene)
        if plan["fmt"] != "hevc":
            plan.update(fmt="hevc", opts=plan["opts"] + ["--profile", "main10", "--rate-control",
                                                          "quality", "--video-quality", "70"])
        data = measure(gate, scene, plan, census.inputs(), root, attempt)
        census.save(scene, data)
        results[scene] = data
    if inputs(dist, revisions, run) != arms:
        raise ValueError("matrix provenance changed")
    verdict = decision(results, attempt)
    census.save("verdict", verdict)
    print(json.dumps(verdict, allow_nan=False))
    return int(verdict["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
