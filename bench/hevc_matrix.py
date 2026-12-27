"""Supplement the pinned fork matrix with five ABBA blocks per HEVC scene."""
import argparse
import json
import os
from pathlib import Path
import statistics
import tempfile

# Alpha remains a refusal / PNG control in the original matrix.
SCENES = ("demo", "title", "cards", "moving", "grid", "footage", "fractal", "three",
          "mattes", "mblur", "moving4k", "cards4k", "deep", "odd", "zoom")
SIDES = ("base", "head")


def hevc_plan(plan):
    if plan["fmt"] == "hevc":
        return plan
    return dict(plan, fmt="hevc", opts=plan["opts"] + ["--profile", "main10", "--rate-control",
                                                     "quality", "--video-quality", "70"])


def block_ratio(rows, metric):
    # Equal weight per ABBA block, including both execution orders.
    return statistics.median(
        sum(r["base"][metric] for r in rows[i:i+2]) / sum(r["plain"][metric] for r in rows[i:i+2])
        for i in range(0, len(rows), 2)
    )


def decision(results, *, codec=True, screened=False):
    if set(results) != set(SCENES):
        raise ValueError("incomplete HEVC corpus")
    holds = {}
    ratios, rss = {}, {}
    for scene, result in results.items():
        rows = result["rows"]
        expected = [("base", "plain"), ("plain", "base")] * 5
        if [tuple(pair) for pair in rows] != expected:
            raise ValueError("expected five complete ABBA blocks")
        issues = list(result["issues"])
        if screened:
            issues.extend(issue for issue in result["quality"]["issues"] if issue not in issues)
        for pair in rows:
            for row in pair.values():
                if (min(row["ns"], row["kib"]) <= 0 or row["cache"]
                        or row["timing"].get("gpu_fallback_frames") or row["timing"].get("reused_frames")):
                    raise ValueError("invalid measurement or unexpected fallback/cache")
        if not screened and len({r["digest"] for pair in rows for r in pair.values()}) != 1:
            issues.append("changed bytes require independent matched-quality review")
        ratios[scene] = block_ratio(rows, "ns")
        rss[scene] = block_ratio(rows, "kib")
        if issues:
            holds[scene] = issues
    worst = min(ratios, key=ratios.get)
    mean = statistics.geometric_mean(ratios.values())
    # Preserve diagnostic aggregates for fully verified slow or high-RSS
    # runs. A separate output review still withholds aggregate credit.
    killed = codec and mean < 1.5
    if holds and not (screened and all(
            issue.startswith(("ns regression over ", "kib regression over "))
            for issues in holds.values() for issue in issues)):
        return dict(status="KILL" if killed else "HOLD", held=holds)
    status = "KILL" if killed else "HOLD" if holds or ratios[worst] < 1 / 1.05 else "PASS"
    return dict(status=status, held=holds, geomean=mean, ratios=ratios, worst=worst,
                rss=dict(geomean=statistics.geometric_mean(rss.values()), ratios=rss, worst=min(rss, key=rss.get)),
                worst_regression_pct=max(0, 100 * (1 / ratios[worst] - 1)))


def measure(gate, scene, plan, sources, root):
    census = gate.census
    rows, checks = [], {}
    export = gate.with_cpu_usage(census.export)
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
    census.save("manifest", dict(run=run, arms=arms, revision=args.revision, scenes=SCENES,
                                 gate=Path("bench/gate.rev").read_text().strip(),
                                 generator=os.environ["GENERATOR"], census=os.environ["CENSUS"]))
    results = {}
    for scene in SCENES:
        plan = hevc_plan(census.plan_for(scene))
        data = measure(gate, scene, plan, census.inputs(), root)
        census.save(scene, data)
        results[scene] = data
    if inputs(dist, revisions, run) != arms:
        raise ValueError("matrix provenance changed")
    verdict = decision(results)
    census.save("verdict", verdict)
    print(json.dumps(verdict, allow_nan=False))
    return int(verdict["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
