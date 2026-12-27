"""One shared HEVC workload per scene, four builds, five mirrored blocks."""
import json
import os
from pathlib import Path
import tempfile
import traceback

from codec_matrix import PAIRS, inputs
from corpus import expected_plan
from corpus_report import census_rows, digest, integer, require
from hevc_matrix import SCENES, block_ratio, decision, hevc_plan
import hevc_quality

ORDER = ("base", "base-stack", "head", "head-stack")
SWEEPS = (ORDER, ORDER[::-1]) * 5
CONTRASTS = {"stock": ("base", "head"), **PAIRS}
MODE = "fresh-process CPU, disk cache off, HEVC Main10 quality 70"


def measure(gate, plan, sources, root, binaries):
    census = gate.census
    export = gate.with_cpu_usage(census.export)
    rows, checks, quality = [], {}, None
    for order in SWEEPS:
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            sweep = {}
            for arm in order:
                # The pinned producer binds cli-repeat at import. Only
                # its target changes, outside the whole-process timer.
                folder = Path(tmp) / arm
                folder.mkdir()
                census.HEAD.symlink_to(binaries[arm])
                try:
                    sweep[arm] = export(plan, folder, "plain")
                finally:
                    census.HEAD.unlink()
            require(census.inputs() == sources, "changed project or media during measurement")
            if rows:
                require(all(sweep[arm]["digest"] == rows[0][arm]["digest"] for arm in ORDER),
                        f"{plan['scene']} unstable movie across trials")
            outputs = {}
            for arm, row in sweep.items():
                key = row["digest"]
                outputs[key] = Path(tmp) / arm / "plain/movie.mp4"
                if key not in checks:
                    try:
                        checks[key] = census.check_output(plan, Path(tmp) / arm / "plain")
                    except Exception as exc:
                        raise hevc_quality.QualityFailure(f"{plan['scene']} {arm}: independent check failed: {exc}") from exc
            if quality is None:
                reference = Path(tmp) / "quality"
                reference.mkdir()
                quality = hevc_quality.measure(census, plan, reference, outputs, checks)
                for name in ("base-codec", "head-codec"):
                    left, right = PAIRS[name]
                    score = hevc_quality.compare(quality, checks, sweep[left]["digest"], sweep[right]["digest"])
                    if score["issues"]:
                        census.save(plan["scene"], dict(plan=plan, sources=sources, rows=[sweep],
                                                        checks=checks, quality=quality, failed=score))
                        raise hevc_quality.QualityFailure(f"{plan['scene']} {name}: {score['issues']}")
                require(census.inputs() == sources, "project or media changed during quality screening")
            rows.append(sweep)
    return dict(plan=plan, sources=sources, rows=rows, checks=checks, quality=quality)


def evaluate(gate, scene, data):
    require(data["plan"] == hevc_plan(expected_plan(scene)), "wrong Main10 workload")
    rows = data["rows"]
    require(tuple(tuple(row) for row in rows) == SWEEPS, "incomplete or reordered four-arm block")
    checks = data["checks"]
    require(set(checks) == {row["digest"] for sweep in rows for row in sweep.values()}, "wrong decode receipts")
    seen = set()
    for sweep in rows:
        for arm, row in sweep.items():
            for field in ("ns", "kib", "bytes"):
                integer(row[field], field, 1)
            timing = row["timing"]
            integer(timing["frames"], "frames", data["plan"]["frames"], data["plan"]["frames"])
            for key in ("gpu_fallback_frames", "reused_frames"):
                integer(timing.get(key, 0), key, 0, 0)
            integer(row["cache"], "cache", 0, 0)
            identity = (arm, row["ns"], row["kib"], digest(row["digest"]))
            require(identity not in seen, "duplicated trial")
            seen.add(identity)
            require(row["digest"] == rows[0][arm]["digest"], "unstable output")
    require(set(data["quality"]["outputs"]) == set(checks), "wrong quality receipts")
    for output in data["quality"]["outputs"].values():
        integer(output["video_bytes"], "video payload", 1)
        if "sse" in output:
            for plane in "YUV":
                errors = output["sse"][plane]
                require(len(errors) == data["plan"]["frames"] and all(type(e) is int and e >= 0 for e in errors),
                        "incomplete or invalid quality evidence")
    result = {}
    for name, (left, right) in CONTRASTS.items():
        # Project the actual run order, never synthesize an application
        # gain by multiplying two unrelated speed ratios.
        labels = {left: "base", right: "plain"}
        pairs = [{labels[k]: v for k, v in sweep.items() if k in labels} for sweep in rows]
        outputs = {row["digest"] for pair in pairs for row in pair.values()}
        subset = dict(rows=pairs, sources=data["sources"], issues=[], checks={k: checks[k] for k in outputs})
        issues = []
        census_rows(scene, subset, issues)
        quality = hevc_quality.compare(data["quality"], checks, rows[0][left]["digest"], rows[0][right]["digest"])
        if quality["issues"] and name in ("base-codec", "head-codec"):
            raise hevc_quality.QualityFailure(f"{scene} {name}: {quality['issues']}")
        # Only the four-arm screen has independent matched-quality evidence.
        # Keep all other pinned validator findings and all ordinary gates.
        issues = [issue for issue in issues if issue != "different file bytes"] + quality["issues"]
        for side in ("base", "plain"):
            if len({pair[side]["bytes"] for pair in pairs}) != 1:
                issues.append(f"{side} unstable output size")
        scores, issues = gate.compare(subset, gate.REGIMES[scene], issues, None)
        result[name] = dict(rows=pairs, issues=issues, scores=scores, quality=quality)
    return result


def reduce_square(results):
    require(set(results) == set(SCENES), "incomplete HEVC corpus")
    contrasts = {}
    for name in CONTRASTS:
        subset = {scene: result[name] for scene, result in results.items()}
        contrasts[name] = decision(subset, codec=name in ("base-codec", "head-codec"), screened=True)
    statuses = {result["status"] for result in contrasts.values()}
    status = "KILL" if "KILL" in statuses else "HOLD" if "HOLD" in statuses else "PASS"
    scenes = {scene: {name: dict(quality=item["quality"], scores=item["scores"],
                                 block_ratios={k: block_ratio(item["rows"], k) for k in ("ns", "kib")})
                      for name, item in result.items()} for scene, result in results.items()}
    return dict(status=status, mode=MODE, contrasts=contrasts, scenes=scenes)


def summary(verdict, results):
    lines = [f"## Four-binary HEVC · {verdict['status']}", MODE,
             "Five mirrored blocks per scene. Each contrast uses the same measured exports.",
             "Changed decodes use a shared RGB8 proxy. This cannot certify native deep precision or BD-rate.",
             "Ratios are left/right. Holds and kills prohibit speed claims.", ""]
    if "error" in verdict:
        return "\n".join(lines + [verdict["error"], ""])
    for name, (left, right) in CONTRASTS.items():
        report = verdict["contrasts"][name]
        lines += [f"### {left} / {right} · {report['status']}", "",
                  "| Scene | Regime | Left s | Right s | Wall × | Left KiB | Right KiB | RSS × | Video bytes R/L | Decode |",
                  "|---|---|---:|---:|---:|---:|---:|---:|---:|---|"]
        for scene in SCENES:
            item = results[scene][name]
            scores, rows = item["scores"], item["rows"]
            time, rss = scores["ns"], scores["kib"]
            lines.append(f"| {scene} | {scores['regime']} | {time['base']/1e9:.3f} | {time['head']/1e9:.3f} | "
                         f"{block_ratio(rows, 'ns'):.4f} | {rss['base']:.0f} | {rss['head']:.0f} | "
                         f"{block_ratio(rows, 'kib'):.4f} | {item['quality']['payload_ratio']:.4f} | {scores['output']} |")
        if "geomean" in report:
            for metric, data in (("Wall", report), ("RSS", report["rss"])):
                worst = data["worst"]
                lines.append(f"\n{metric} geomean {data['geomean']:.4f}×, worst {worst} {data['ratios'][worst]:.4f}×.")
        if report["held"]:
            lines.append("\nHeld scenes include " + ", ".join(report["held"]) + ".")
        lines.append("")
    return "\n".join(lines)


def main():
    if (os.environ.get("GITHUB_REPOSITORY") != "arnav-hiwarkar/effectcraft"
            or os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("GITHUB_REF") != "refs/heads/10wh/all"):
        raise ValueError("requires the fork batch-head workflow")
    root = Path("matrix/hevc-square").resolve()
    root.mkdir(parents=True)
    os.environ["BENCH"] = str(root)
    for key in list(os.environ):
        if key.startswith("EFFECTCRAFT_"):
            del os.environ[key]
    import ci_gate as gate
    from matrix_evidence import RELEASE

    census = gate.census
    census.REPORT = Path("report/hevc-square")
    census.REPORT.mkdir(parents=True)
    results = {}
    try:
        dist = Path("dist").resolve()
        revisions = dict(base=os.environ["BASE_SHA"], head=os.environ["GITHUB_SHA"])
        require(revisions["base"] == RELEASE and revisions["head"] != RELEASE, "wrong release comparison")
        require(Path("bench/gate.rev").read_text().strip() == revisions["head"], "mixed gate and candidate")
        run = os.environ["GITHUB_RUN_ID"] + "." + os.environ["GITHUB_RUN_ATTEMPT"]
        arms = inputs(dist, revisions, run)
        binaries = {arm: dist / arm / "effectcraft-cli" if arm.endswith("-stack") else dist / arm for arm in ORDER}
        for binary in binaries.values():
            census.invoke(binary, "--help")
        census.BASE.symlink_to(binaries["base"])
        census.save("manifest", dict(run=run, arms=arms, mode=MODE, gate=revisions["head"], scenes=SCENES,
                                     generator=os.environ["GENERATOR"], census=os.environ["CENSUS"], sweeps=SWEEPS))
        # Validate all projects with the pinned baseline before timing.
        # The custom mixed-codec projects retain run_corpus's own guard.
        plans = {scene: hevc_plan(census.plan_for(scene)) for scene in SCENES}
        sources = census.inputs()
        require(len({sources[s + ".ecproj"] for s in SCENES}) == len(SCENES), "duplicate workload")
        for scene, plan in plans.items():
            data = measure(gate, plan, sources, root, binaries)
            census.save(scene, data)
            results[scene] = evaluate(gate, scene, data)
            print(scene, "five complete blocks", flush=True)
        require(inputs(dist, revisions, run) == arms, "four-binary artifacts changed")
        verdict = reduce_square(results)
    except Exception as exc:
        traceback.print_exc()
        verdict = dict(status="KILL" if isinstance(exc, hevc_quality.QualityFailure) else "INCOMPLETE",
                       mode=MODE, error=str(exc), completed=list(results))
    census.save("verdict", verdict)
    (census.REPORT / "summary.md").write_text(summary(verdict, results), encoding="utf-8")
    print(json.dumps({k: v for k, v in verdict.items() if k != "scenes"}, allow_nan=False))
    return int(verdict["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
