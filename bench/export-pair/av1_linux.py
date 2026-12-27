"""Diagnostic Linux AV1 upload + encode comparison. Never changes Auto."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
from statistics import median
import subprocess
import tempfile
import time

from hardware_corpus import scenes
from hardware_rd import ORDER, curves, score, timed_movie
from run import digest


def device_index(text, major, minor):
    # Match the kernel device, even with multiple GPUs of the same model.
    matches = []
    sections = re.split(r"^GPU(\d+):\s*$", text, flags=re.M)
    for index, section in zip(sections[1::2], sections[2::2], strict=True):
        def field(name):
            values = re.findall(rf"^\s*{name}\s*=\s*(\S+)", section, re.M)
            return values[0] if len(values) == 1 else None

        if (field("hasRender"), field("renderMajor"), field("renderMinor")) == (
                "true", str(major), str(minor)):
            matches.append(int(index))
    if len(matches) != 1:
        raise ValueError("need one Vulkan device matching the VAAPI DRM render node")
    return matches[0]


def identify(node):
    path = Path(f"/dev/dri/renderD{node}")
    if not path.is_char_device():
        raise ValueError(f"missing DRM device {path}")
    dev = path.stat().st_rdev
    pci = Path("/sys/class/drm") / path.name / "device"
    vendor = (pci / "vendor").read_text().strip()
    if vendor not in ("0x1002", "0x8086"):
        raise ValueError("expected AMD or Intel")
    info = subprocess.check_output(["vulkaninfo"], text=True, timeout=45)
    index = device_index(info, os.major(dev), os.minor(dev))
    return dict(vaapi=str(path), vulkan=str(index), vendor=vendor, pci=pci.resolve().name,
                device=(pci / "device").read_text().strip())


def encode(api, device, job, target, movie, frames):
    w, h = job.size
    mode = job.mode
    rc = ["-rc_mode", mode.upper() if api == "vaapi" else mode]
    if mode == "cqp":
        rc += ["-global_quality" if api == "vaapi" else "-qp", str(target)]
    else:
        peak = target * (2 if mode == "vbr" else 1)
        rc += ["-b:v", f"{target}k", "-maxrate", f"{peak}k", "-bufsize", f"{2 * target}k"]
    cmd = ["ffmpeg", "-nostdin", "-hide_banner", "-v", "error", "-xerror", "-n",
           "-init_hw_device", f"{api}=gpu:{device[api]}", "-filter_hw_device", "gpu",
           "-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", f"{w}x{h}",
           "-framerate", "30", "-i", job.reference, "-frames:v", str(frames),
           "-vf", "format=nv12,hwupload", "-c:v", f"av1_{api}", "-g", "60", "-bf", "0",
           "-color_range", "tv", "-colorspace", "bt709", "-color_trc", "bt709",
           "-color_primaries", "bt709", *rc, movie]
    start = time.perf_counter_ns()
    subprocess.run(cmd, check=True, timeout=600, stdout=subprocess.PIPE)
    return (time.perf_counter_ns() - start) // 1000


def verdict(rows):
    if any(r["bd_pct"] > 0 or r["worst_speed"] < 1 for r in rows):
        return "kill"
    if not rows or any(r["mean_speed"] <= 1 for r in rows):
        return "inconclusive"
    return "candidate"


def measure(job, device, reducer, root, emit):
    points = []
    for rank, target in enumerate(job.targets, 1):
        times = {"base": [], "head": []}
        hashes = {}
        for arm in ORDER:
            api = "vaapi" if arm == "base" else "vulkan"
            movie = root / f"{arm}.mp4"
            movie.unlink(missing_ok=True)
            times[arm].append(encode(api, device, job, target, movie, job.frames))
            sha = digest(movie)
            if hashes.setdefault(arm, sha) != sha:
                raise ValueError(f"unstable {api} movie at {target}")
        for arm, samples in times.items():
            movie = root / f"{arm}.mp4"
            with timed_movie(movie, hashes[arm]):
                result = score(movie, job, root, None)
            emit(arm=arm, target=target, wall_us=samples, movie_sha256=hashes[arm], **result)
            # CQP decreases with increasing quality. The reducer needs increasing
            # sweep keys and uses actual packet bytes for the bitrate axis.
            points.append(" ".join(map(str, [arm, rank, result["video_bytes"],
                                             round(median(samples)), *result["quality"]])))
    report = subprocess.check_output([reducer, "--wall-us"], input="\n".join(points) + "\n",
                                     text=True, timeout=30)
    return curves(report)["curves"]


def jobs(plan, mode):
    config = json.loads(plan.read_text())
    w, h = config["size"]
    frames = config["frames"]
    names = scenes([w, h])
    targets = config["qindex" if mode == "cqp" else "kbps"]
    lo, hi = (1, 255) if mode == "cqp" else (50, 100000)
    if (config["codec"] != "av1" or set(config["scenes"]) != set(names)
            or any(type(x) is not int or x <= 0 for x in (w, h, frames))
            or w % 2 or h % 2 or len(targets) < 4
            or any(type(t) is not int or not lo <= t <= hi for t in targets)
            or targets != sorted(set(targets), reverse=mode == "cqp")):
        raise ValueError("need full AV1 cohort, even I420 geometry and ordered rate ladder")
    result = {}
    for name in names:
        ref = (plan.parent / config["scenes"][name]["reference"]).resolve()
        if ref.stat().st_size != w * h * frames * 3 // 2:
            raise ValueError(f"incomplete or extra I420 frames for {name}")
        result[name] = argparse.Namespace(codec="av1", size=[w, h], frames=frames,
                                          mode=mode, targets=targets, reference=ref)
    return result


def source_hashes(cohort):
    hashes = {name: digest(job.reference) for name, job in cohort.items()}
    if len(set(hashes.values())) != len(cohort):
        raise ValueError("duplicate reference content across scenes")
    return hashes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", type=Path)
    parser.add_argument("reducer", type=Path)
    parser.add_argument("node", type=int)
    parser.add_argument("mode", choices=("cbr", "vbr", "cqp"))
    args = parser.parse_args()

    def emit(**row):
        print(json.dumps(row, allow_nan=False), flush=True)

    cohort = jobs(args.plan, args.mode)
    device = identify(args.node)
    binaries = [Path(shutil.which(name) or name) for name in ("ffmpeg", "ffprobe", "vulkaninfo")]
    binaries.append(args.reducer.resolve())
    pins = {str(p): digest(p) for p in binaries}
    filters = subprocess.check_output(["ffmpeg", "-hide_banner", "-filters"], text=True, timeout=30)
    if not re.search(r"^\s*\S+\s+libvmaf\s", filters, re.M):
        raise ValueError("scoring requires FFmpeg with libvmaf")
    sources = source_hashes(cohort)
    emit(device=device, binaries=pins, mode=args.mode, base="vaapi", head="vulkan",
         regime="HW fresh-process I420 upload+encode+MP4", order=ORDER)
    first = next(iter(cohort.values()))
    with tempfile.TemporaryDirectory() as td:
        for api in ("vaapi", "vulkan"):
            encode(api, device, first, first.targets[0], Path(td) / f"{api}.mp4", 1)
    results = []
    for name, job in cohort.items():
        sha = sources[name]
        emit(scene=name, source_sha256=sha, size=job.size, frames=job.frames)
        try:
            with tempfile.TemporaryDirectory() as td:
                data = measure(job, device, binaries[-1], Path(td), emit)
            if digest(job.reference) != sha:
                raise ValueError("reference changed")
            results.append(verdict(list(data.values())))
            emit(scene=name, curves=data, verdict=results[-1])
        except (ValueError, subprocess.SubprocessError, OSError) as exc:
            results.append("inconclusive")
            emit(scene=name, verdict=results[-1], error=str(exc))
    if identify(args.node) != device or pins != {str(p): digest(p) for p in binaries}:
        raise ValueError("device or tools changed")
    overall = "kill" if "kill" in results else (
        "candidate" if all(v == "candidate" for v in results) else "inconclusive")
    emit(overall=overall)
    return int(overall != "candidate")


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as exc:
        print(json.dumps(dict(overall="inconclusive", error=str(exc))))
        raise SystemExit(2)
