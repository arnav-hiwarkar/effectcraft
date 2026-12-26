"""Software Vulkan diagnostics only. Never infer hardware speed from these timings."""
import array
import hashlib
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
import traceback
from fractions import Fraction
from pathlib import Path

from repeat import BASE, HEAD, PROJ, CORPUS, REPS, decode, invoke, require, sha

SIDES = ("base", "head")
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


def export(plan, root, side, trial, deadline):
    output = root / side
    output.mkdir()
    png = plan["fmt"] == "png"
    path = output / ("f_[#####].png" if png else "movie.mp4")
    metrics = root / (side + ".rss")
    log = REPORT / f"{plan['scene']}-{trial}-{side}.log"
    cmd = ["/usr/bin/time", "-f", "%M", "-o", metrics, BASE if side == "base" else HEAD,
           "render", "--gpu", "--json", "--project", PROJ / (plan["scene"] + ".ecproj"),
           "--comp", plan["comp"], "--format", plan["fmt"], "--out", path, *plan["opts"]]
    with log.open("w") as stream:
        start = time.monotonic_ns()
        result = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=stream, check=True,
                                timeout=min(900, max(1, deadline - time.monotonic())))
        elapsed = time.monotonic_ns() - start
    timing = json.loads(result.stdout)["rendered"][0]["timing"]
    require(timing["frames"] == plan["frames"], "frame count")
    files = sorted(output.iterdir())
    require(len(files) == (plan["frames"] if png else 1), "output count")
    require(all(f.stat().st_size > 0 for f in files), "empty output")
    if png:
        require([f.name for f in files] == [f"f_{i:05}.png" for i in range(plan["frames"])],
                "PNG numbering")
    digest = hashlib.sha256("".join(map(sha, files)).encode()).hexdigest()
    stderr = log.read_text(errors="replace")
    transfers = re.findall(r"gpu transfers: (\d+) uploads \((\d+) bytes\), "
                           r"(\d+) readbacks \((\d+) bytes\) so far", stderr)
    # These counters include any intermediate effects. They do not prove packed-only residency.
    totals = dict(zip(("uploads", "upload_bytes", "reads", "read_bytes"),
                      map(int, transfers[-1]))) if transfers else {}
    return dict(ns=elapsed, kib=int(metrics.read_text()), timing=timing, transfers=totals,
                bytes=sum(f.stat().st_size for f in files), digest=digest,
                gpu_error=bool(re.search(r"retired$|panicked at|GPU declined the frame", stderr, re.MULTILINE)))


def run_pair(data, manifest, trial, deadline):
    plan = data["plan"]
    scene = plan["scene"]
    order = SIDES if trial % 2 == 0 else SIDES[::-1]
    row = {}
    data["rows"].append(row)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for side in order:
            row[side] = export(plan, root, side, trial, deadline)
            save(scene, data)
        adapters = set()
        for side, r in row.items():
            timing = r["timing"]
            renderer, _, adapter = timing["renderer"].partition("; attached GPU adapter: ")
            require(renderer.startswith("GPU Acceleration (") and "llvmpipe" in adapter.lower()
                    and adapter.endswith("(Vulkan)"), f"{side} renderer {timing['renderer']}")
            adapters.add(adapter)
        require(len(adapters) == 1, "different adapters")
        adapter, = adapters
        require(adapter == manifest.setdefault("adapter", adapter), "changed adapter")
        for side, r in row.items():
            require(not r["timing"].get("gpu_fallback_frames") and not r["gpu_error"],
                    f"{side} GPU loss or CPU fallback")
            require(r["transfers"].get("reads", 0) > 0, f"{side} missing transfer evidence")
            require(r["ns"] > 0 and r["kib"] > 0, "invalid elapsed time or RSS")
            key = r["digest"]
            if key not in data["checks"]:
                data["checks"][key] = check_output(plan, root / side)
        require(inputs() == data["sources"], "project or media changed during trial")
        require(len(data["checks"]) == 1, "different bytes, quality review needed")
        save(scene, data)
        print(scene, trial+1, [(s, r["transfers"], r["timing"]["renderer"]) for s, r in row.items()])


def main():
    require(REPS == 5 and sorted(CORPUS) == sorted(FRAMES), "unexpected trial matrix")
    run = os.environ["GITHUB_RUN_ID"] + "." + os.environ["GITHUB_RUN_ATTEMPT"]
    previous = os.environ["BASE_RUN"] + "." + os.environ["BASE_ATTEMPT"]
    manifest = {k: os.environ[k] for k in ("BASE", "HEAD_REV", "PATCH", "LIB_REV", "HARNESS",
                                           "GITHUB_SHA", "BASE_WORKFLOW_REV", "WGPU_BACKEND")}
    manifest.update(run=run, baseline_run=previous, binaries={}, software_vulkan_only=True)
    for side, rev, binary in (("base", "BASE", BASE), ("head", "HEAD_REV", HEAD)):
        require(Path(f"dist/{side}.rev").read_text().strip() == manifest[rev], "wrong commit")
        expected = previous if side == "base" else run
        require(Path(f"dist/{side}.run").read_text().strip() == expected, "unexpected run or attempt")
        manifest["binaries"][side] = sha(binary)
        invoke(binary, "--help")
    save("manifest", manifest)
    deadline = time.monotonic() + 100 * 60
    plans, held, results = {}, {}, {}
    order = ["moving"] + [s for s in CORPUS if s != "moving"]
    for scene in order:
        try:
            plans[scene] = plan_for(scene)
        except Exception as exc:
            held[scene] = f"fixture: {exc}"
            traceback.print_exc()
    sources = inputs()
    datasets = {s: dict(plan=plan, sources=sources, rows=[], checks={}) for s, plan in plans.items()}
    # Visit every supported scene once before spending budget on further repetitions.
    for trial in range(REPS):
        for scene, data in datasets.items():
            if scene in held:
                continue
            try:
                require(time.monotonic() < deadline, "software adapter budget exhausted")
                run_pair(data, manifest, trial, deadline)
            except Exception as exc:
                traceback.print_exc()
                held[scene] = str(exc)
                data["issue"] = str(exc)
                save(scene, data)
            save("manifest", manifest)
            save("holds", held)
            if "adapter" not in manifest:
                held.update({s: "no verified adapter in first pair" for s in datasets if s not in held})
                break
    for scene, data in datasets.items():
        if scene in held:
            continue
        rows = data["rows"]
        require(len(rows) == REPS, "partial trial")
        result = {}
        for metric in ("ns", "kib"):
            before, after = (statistics.median(r[s][metric] for r in rows) for s in SIDES)
            result[metric] = dict(base=before, head=after, ratio=before/after)
        if result["ns"]["ratio"] < 1:
            held[scene] = "software elapsed regression"
        results[scene] = result
        print(scene, result)
    summary = dict(diagnostic_only=True, software_vulkan_only=True, scenes=results, held=held)
    if len(results) == len(CORPUS):
        for metric in ("ns", "kib"):
            ratios = {k: v[metric]["ratio"] for k, v in results.items()}
            worst = min(ratios, key=ratios.get)
            summary[metric] = dict(geomean=statistics.geometric_mean(ratios.values()),
                                   worst=worst, worst_regression_pct=max(0, 100*(1/ratios[worst]-1)))
            print(metric, summary[metric])
    save("summary", summary)
    require(not held, f"held scenes {held}")


if __name__ == "__main__":
    main()
