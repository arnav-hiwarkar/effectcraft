"""Paired end-to-end macOS exports. Fail on any fallback or missing result."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import statistics as stats
import subprocess
import time
from corpus import CODECS, SCENES, spec

work = Path(os.environ["BENCH"])
keep = work / "keep"
bin_dir = Path("target/release/examples").resolve()
vt = Path("helpers/videotoolbox/target/release/effectcraft-helper-videotoolbox").resolve()
helpers = {"vt": vt, "builtin": "-", "capture": bin_dir / "null_helper"}
markers = {"vt": "hardware encoder: VideoToolbox", "builtin": "built-in software encoder (not a hardware encoder)",
           "capture": "measurement, not hardware"}
rounds = 5

def export(scene, codec, mode, rep, raw=None):
    project = work / "proj" / (scene + ".ecproj")
    output = work / "out" / f"{scene}-{mode}-{codec}-{rep}.mp4"
    kbps = "60000" if scene.endswith("4k") else "15000"
    env = os.environ.copy()
    if raw:
        env["EC_RAW_REFERENCE"] = str(raw)
    args = ["/usr/bin/time", "-l", bin_dir / "hardware_export", helpers[mode],
            project, "Main", output, codec, kbps]
    started = time.perf_counter()
    proc = subprocess.run(args, text=True, capture_output=True, timeout=360, env=env)
    elapsed = time.perf_counter() - started
    row = dict(scene=scene, codec=codec, mode=mode, rep=rep, wall=elapsed,
               kbps=kbps, report=proc.stdout.strip())
    rss = re.search(r"(\d+)\s+maximum resident set size", proc.stderr)
    row.update(rss_bytes=int(rss[1]) if rss else None, size=output.stat().st_size if output.exists() else 0)
    print(json.dumps(row))
    if (proc.returncode or not row["size"] or markers[mode] not in proc.stdout
            or "hardware encoding was not used" in proc.stdout or not rss
            or "Software Rendering" not in proc.stdout):
        raise RuntimeError(f"invalid {scene}/{codec}/{mode} export: {proc.stderr}")
    if rep == 1:
        output.rename(keep / f"{scene}-{mode}-{codec}.mp4")
    else:
        output.unlink()
    return elapsed, row["rss_bytes"]

def capture(scene):
    width, height, fps, frames = spec(scene)
    expected = width * height * 3 // 2 * frames
    if expected > 600_000_000 or shutil.disk_usage(work).free < 3 * expected:
        raise RuntimeError("reference exceeds disk budget")
    hashes = []
    for codec in CODECS:
        raw = work / "out" / f"{scene}-{codec}.yuv"
        export(scene, codec, "capture", 0, raw)
        if raw.stat().st_size != expected:
            raise RuntimeError(f"{scene}: wrong number of reference samples")
        digest = hashlib.sha256()
        with raw.open("rb") as source:
            for chunk in iter(lambda: source.read(1 << 20), b""):
                digest.update(chunk)
        hashes.append(digest.hexdigest())
        if codec == CODECS[0]:
            with (keep / f"{scene}.yuv.gz").open("xb") as output:
                subprocess.run(["gzip", "-1", "-c", raw], stdout=output, check=True)
        raw.unlink()
    if hashes[0] != hashes[1]:
        raise RuntimeError(f"reference exports disagree for {scene}: {hashes}")
    (keep / f"{scene}.sha256").write_text(hashes[0])
    print(f"source {scene} {width}x{height} {fps} {frames} yuv420p limited bt709 {hashes[0]}")

by_codec = {codec: {} for codec in CODECS}
for scene in SCENES:
    capture(scene)
    for codec in CODECS:
        samples = {"builtin": [], "vt": []}
        for rep in range(1, rounds + 1):
            for mode in (["builtin", "vt"] if rep % 2 else ["vt", "builtin"]):
                samples[mode].append(export(scene, codec, mode, rep))
        before, after = [stats.median(x[0] for x in group) for group in samples.values()]
        peak = {k: max(x[1] for x in group) for k, group in samples.items()}
        by_codec[codec][scene] = before / after
        print(f"median {scene} {codec} {before:.4f} -> {after:.4f} s, {before/after:.4f}x; process peak RSS bytes {peak}")
for codec, speeds in by_codec.items():
    print(f"{codec} geomean {stats.geometric_mean(speeds.values()):.4f}x, "
          f"worst {min(speeds,key=speeds.get)} {(1/min(speeds.values())-1)*100:+.2f}% time")

# Exceptional requests are never counted in performance. The existing output-size policy
# crops each odd dimension by one before either encoder sees the picture.
odd = work / "proj" / "odd.ecproj"
for codec in CODECS:
    output = keep / f"odd-{codec}.mp4"
    args = [bin_dir / "hardware_export", vt, odd, "Main", output, codec, "2500"]
    result = subprocess.run(args, text=True, capture_output=True, check=True, timeout=60)
    if markers["vt"] not in result.stdout:
        raise RuntimeError(f"odd size: expected 641x361 -> 640x360 on VT: {result.stdout}")
    print("geometry", codec, "641x361 -> 640x360", result.stdout)
    params = json.dumps(dict(comp="Main", format=codec, channels="rgba"))
    refused = subprocess.run([bin_dir.parent / "effectcraft-cli", "--project", odd, "exec",
                              "renderQueue.add", params], capture_output=True, text=True, timeout=30)
    if refused.returncode == 0 or "no alpha channel" not in refused.stderr + refused.stdout:
        raise RuntimeError(f"RGBA was not explicitly refused for {codec}: {refused.stderr}")
    print(codec, "RGBA refused before queueing")
output = keep / "main10.mp4"
result = subprocess.run([bin_dir / "main10_export", vt, odd, "Main", output, "hevc", "2500"],
                        text=True, capture_output=True, check=True, timeout=60)
if "hardware encoding was not used" not in result.stdout or "8-bit only" not in result.stdout:
    raise RuntimeError(f"Main10 fallback not declared: {result.stdout}")
print("Main10 software fallback", result.stdout)
