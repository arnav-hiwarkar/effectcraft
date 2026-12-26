"""Diagnostic with a keyint-adjusted baseline. Timings never grant promotion."""
import array
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import traceback
from fractions import Fraction
from pathlib import Path

from census_avc import PINS, VARIANT, avc_evidence, lineage
from corpus import FRAMES, aggregate, comparison, expected_plan
from repeat import BASE, HEAD, PROJ, CORPUS, REPS, decode, export, invoke, require, sha

SIDES = ("base", "plain")
REPORT = Path("report")


def save(name, obj):
    (REPORT / (name + ".json")).write_text(json.dumps(obj, indent=2, allow_nan=False))


def inputs():
    return {p.name: sha(p) for p in sorted(PROJ.iterdir()) if p.is_file()}


def plan_for(scene):
    invoke(sys.executable, "tools/bench/gen.py", BASE, scene)
    plan = expected_plan(scene)
    comp, fps = plan["comp"], Fraction(plan["fps"])
    project = json.loads((PROJ / (scene + ".ecproj")).read_text())
    item, = [v["kind"] for v in project["items"].values() if v["name"] == comp]
    rate = item["frame_rate"]
    require([item["width"], item["height"]] == plan["requested"], "source geometry")
    require(Fraction(rate["num"], rate["den"]) == fps, "source frame rate")
    require(item["duration"] * fps == plan["frames"] * 254016000000, "source duration")
    return plan


def sample(*args):
    return subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-xerror", *args,
                           "-frames:v", "1", "-f", "rawvideo", "-"],
                          check=True, timeout=90, stdout=subprocess.PIPE).stdout


def check_output(plan, path):
    video, audio = decode(plan, path)
    result = {"decoded": hashlib.sha256(json.dumps([video, audio]).encode()).hexdigest()}
    if plan["scene"] == "alpha":
        alpha = sample("-i", path / "f_00030.png", "-vf", "alphaextract")
        require(min(alpha) == 0 and 0 < max(alpha) < 255, "missing partial transparency")
        result["alpha_range"] = [min(alpha), max(alpha)]
    if plan["scene"] == "deep":
        raw = sample("-i", path / "movie.mp4", "-pix_fmt", "+yuv420p10le")
        levels = array.array("H", raw[:plan["width"] * plan["height"] * 2])
        require(len(levels) == plan["width"] * plan["height"] and max(levels) <= 1023,
                "invalid luma plane")
        result["first_frame_luma_levels"] = len(set(levels))
    if plan["audio"]:
        pcm = subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-xerror", "-i",
                              path / "movie.mp4", "-map", "0:a:0", "-f", "s16le", "-"],
                             check=True, timeout=90, stdout=subprocess.PIPE).stdout
        require(any(pcm), "silent footage")
        result["pcm_sha256"] = hashlib.sha256(pcm).hexdigest()
    return result


def run_scene(scene):
    plan = plan_for(scene)
    sources = inputs()
    rows, checked, issues = [], {}, []
    data = dict(baseline=VARIANT, plan=plan, sources=sources, rows=rows, checks=checked, issues=issues)
    for i in range(REPS):
        order = SIDES if i % 2 == 0 else SIDES[::-1]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            row = {s: export(plan, root, s) for s in order}
            rows.append(row)
            save(scene, data)
            for s in order:
                r = row[s]
                require(r["ns"] > 0 and r["kib"] > 0, "invalid elapsed time or RSS")
                if r["timing"].get("gpu_fallback_frames") or r["cache"]:
                    issues.append(f"{s} unexpected fallback or cache")
                # Exact file duplicates need only one independent decode per scene.
                key = r["digest"]
                if key not in checked:
                    receipt = checked[key] = {}
                    if plan["fmt"] == "h264":
                        receipt["avc"] = {}
                        try:
                            avc_evidence(root / s / "movie.mp4", plan, receipt["avc"])
                        except Exception as exc:
                            traceback.print_exc()
                            receipt["avc_error"] = str(exc)
                            issues.append(f"{s} AVC configuration or sync evidence failed")
                    # Preserve the independent seek and suffix decode even on a plan mismatch.
                    try:
                        receipt.update(check_output(plan, root / s))
                    except Exception as exc:
                        traceback.print_exc()
                        receipt["error"] = str(exc)
                        issues.append(f"{s} independent verification failed")
            require(inputs() == sources, "project or media changed during trial")
            save(scene, data)
    if len(checked) != 1:
        issues.append("different file bytes, quality review needed")
    if plan["fmt"] == "h264":
        if any("avc_error" in receipt for receipt in checked.values()):
            save(scene, data)
            raise ValueError(f"{scene}: unverified AVC comparison")
        if len({receipt["avc"]["options"] for receipt in checked.values()}) != 1:
            issues.append("AVC encoder options differ across arms or repetitions")
            save(scene, data)
            raise ValueError(f"{scene}: unmatched encoder configurations")
    result = comparison(rows)
    if result["ns"]["ratio"] < 1:
        issues.append("elapsed regression")
    result["issues"] = issues
    save(scene, data)
    return result


def main():
    require(REPS == 5 and sorted(CORPUS) == sorted(FRAMES), "unexpected trial matrix")
    run = os.environ["GITHUB_RUN_ID"] + "." + os.environ["GITHUB_RUN_ATTEMPT"]
    manifest = {k: os.environ[k] for k in (*PINS, "GITHUB_SHA")}
    manifest.update(lineage(manifest, Path("dist")))
    manifest.update(run=run, binaries={})
    for side, rev, binary in (("base", "BASE", BASE), ("head", "HEAD_REV", HEAD)):
        require(Path(f"dist/{side}.rev").read_text().strip() == manifest[rev], "wrong commit")
        require(Path(f"dist/{side}.run").read_text().strip() == run, "mixed run or attempt")
        manifest["binaries"][side] = sha(binary)
        invoke(binary, "--help")
    save("manifest", manifest)
    results, failures = {}, []
    for scene in CORPUS:
        try:
            results[scene] = run_scene(scene)
            print(scene, results[scene])
            if results[scene]["issues"]:
                failures.append(scene)
        except Exception:
            traceback.print_exc()
            failures.append(scene)
    summary = dict(diagnostic_only=True, baseline=VARIANT, scenes=results, held=failures)
    if len(results) == len(CORPUS):
        for metric in ("ns", "kib"):
            summary[metric] = aggregate(results, metric)
            print(metric, summary[metric])
    save("summary", summary)
    require(not failures, f"held scenes {failures}")


if __name__ == "__main__":
    main()
