"""Diagnostic of two existing fork revisions. Timings never grant promotion."""
import array
import hashlib
import json
import os
import statistics
import subprocess
import sys
import tempfile
import traceback
from fractions import Fraction
from pathlib import Path

from repeat import BASE, HEAD, PROJ, CORPUS, REPS, decode, export, invoke, require, sha

SIDES = ("base", "plain")
REPORT = Path("report")
FRAMES = dict(demo=300, title=180, cards=90, moving=60, grid=60, footage=60,
              fractal=30, three=30, mattes=30, mblur=30, moving4k=30, cards4k=30,
              alpha=60, deep=30, odd=60)


def save(name, obj):
    (REPORT / (name + ".json")).write_text(json.dumps(obj, indent=2, allow_nan=False))


def inputs():
    return {p.name: sha(p) for p in sorted(PROJ.iterdir()) if p.is_file()}


def plan_for(scene):
    invoke(sys.executable, "tools/bench/gen.py", BASE, scene)
    comp = "EffectCraft Intro" if scene == "demo" else "Main"
    w, h = ((3840, 2160) if scene.endswith("4k") else
            (1919, 1079) if scene == "odd" else (1920, 1080))
    n = FRAMES[scene]
    fps = Fraction(30000, 1001) if scene == "demo" else Fraction(30)
    project = json.loads((PROJ / (scene + ".ecproj")).read_text())
    item, = [v["kind"] for v in project["items"].values() if v["name"] == comp]
    rate = item["frame_rate"]
    require((item["width"], item["height"]) == (w, h), "source geometry")
    require(Fraction(rate["num"], rate["den"]) == fps, "source frame rate")
    require(item["duration"] * fps == n * 254016000000, "source duration")
    fmt = {"alpha": "png", "deep": "hevc"}.get(scene, "h264")
    audio = scene == "footage"
    opts = ["--audio", "on" if audio else "off", "--keyint", str(min(30, n // 3))]
    if fmt == "png":
        opts = ["--channels", "rgba"]
    if fmt == "hevc":
        opts += ["--profile", "main10", "--rate-control", "quality", "--video-quality", "70"]
    return dict(scene=scene, comp=comp, frames=n, fps=str(fps), fmt=fmt, opts=opts,
                width=w & ~1, height=h & ~1, requested=[w, h], audio=audio)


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
    data = dict(plan=plan, sources=sources, rows=rows, checks=checked, issues=issues)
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
                    try:
                        checked[key] = check_output(plan, root / s)
                    except Exception as exc:
                        traceback.print_exc()
                        checked[key] = {"error": str(exc)}
                        issues.append(f"{s} independent verification failed")
            require(inputs() == sources, "project or media changed during trial")
            save(scene, data)
    if len(checked) != 1:
        issues.append("different file bytes, quality review needed")
    result = {}
    for metric in ("ns", "kib"):
        before, after = (statistics.median(r[s][metric] for r in rows) for s in SIDES)
        result[metric] = dict(base=before, head=after, ratio=before/after)
    if result["ns"]["ratio"] < 1:
        issues.append("elapsed regression")
    result["issues"] = issues
    save(scene, data)
    return result


def main():
    require(REPS == 5 and sorted(CORPUS) == sorted(FRAMES), "unexpected trial matrix")
    run = os.environ["GITHUB_RUN_ID"] + "." + os.environ["GITHUB_RUN_ATTEMPT"]
    manifest = {k: os.environ[k] for k in ("BASE", "HEAD_REV", "PATCH", "LIB_REV", "HARNESS", "GITHUB_SHA")}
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
    summary = dict(diagnostic_only=True, scenes=results, held=failures)
    if len(results) == len(CORPUS):
        for metric in ("ns", "kib"):
            ratios = {k: v[metric]["ratio"] for k, v in results.items()}
            worst = min(ratios, key=ratios.get)
            summary[metric] = dict(geomean=statistics.geometric_mean(ratios.values()),
                                   worst=worst, worst_regression_pct=max(0, 100*(1/ratios[worst]-1)))
            print(metric, summary[metric])
    save("summary", summary)
    require(not failures, f"held scenes {failures}")


if __name__ == "__main__":
    main()
