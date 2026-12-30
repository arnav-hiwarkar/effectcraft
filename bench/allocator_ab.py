"""Linux H04 screen. One build, fresh processes, paired process wall and VmHWM."""
import argparse
from fractions import Fraction
import hashlib
import json
import os
from pathlib import Path
import re
import resource
from statistics import median
import subprocess
import tempfile
import time

ORDERS = (("stock", "mi", "arena"), ("arena", "stock", "mi"), ("stock", "arena", "mi"))


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def verdict(pairs):
    """Never pool different scenes or cache states. Recovery is elapsed time saved."""
    if not pairs:
        raise ValueError("empty series")
    reference = pairs[0]["stock"]["files"]
    frames = pairs[0]["stock"]["frames"]
    if not reference or any(set(p) != set(ORDERS[0]) or any(
            r["files"] != reference or r["frames"] != frames or r["ns"] <= 0 or r["kib"] <= 0
            for r in p.values()) for p in pairs):
        raise ValueError("incomplete trial, invalid measurement or changed output")
    live_admission = all(
        p["arena"].get("requested_png_headroom")
        and 0 <= p["arena"].get("window_declines", -1) < p["arena"].get("window_checks", 0)
        for p in pairs)
    result = {}
    for arm in ("mi", "arena"):
        speed = median(p["stock"]["ns"] / p[arm]["ns"] for p in pairs)
        peak = max(p[arm]["kib"] / p["stock"]["kib"] for p in pairs)
        result[arm] = dict(speed=speed, worst_peak_ratio=peak,
                           qualifies=len(pairs) >= 5 and speed >= 1.15 and peak <= 1.10
                           and (arm != "arena" or live_admission))
    savings = {a: median(Fraction(p["stock"]["ns"] - p[a]["ns"], p["stock"]["ns"])
                         for p in pairs) for a in result}
    recovery = savings["arena"] / savings["mi"] if savings["mi"] > 0 else None
    result["recovery"] = float(recovery) if recovery is not None else None
    if len(pairs) < 5:
        decision = "screen"
    elif result["mi"]["qualifies"]:
        decision = "prefer guarded mimalloc"
    elif not all(p["arena"]["hits"] > 0 for p in pairs):
        decision = "no consistent arena reuse"
    elif not live_admission:
        decision = "no confirmed live window admission"
    elif recovery is None:
        decision = "no positive mimalloc delta"
    elif recovery < 0.5:
        decision = "kill arena"
    elif result["arena"]["qualifies"]:
        decision = "promote arena"
    else:
        decision = "hold"
    return result | {"decision": decision}


def measure(binary, arm, baseline, project, fmt, channels, cache, dest):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("EFFECTCRAFT_", "MIMALLOC_", "MALLOC_"))
           and k not in ("LD_PRELOAD", "GLIBC_TUNABLES")}
    env.update(EFFECTCRAFT_STAGE_CREDITS="1", RAYON_NUM_THREADS="4")
    dest.mkdir()
    output = dest / ("frame_[#####].png" if fmt == "png" else "movie.mp4")
    cmd = [binary, "render", "--json", "--project", project, "--format", fmt,
           "--channels", channels, "--disk-cache", cache, "--out", output]
    if arm == "mi":
        env["EFFECTCRAFT_SYSTEM_PEAK_KIB"] = str(baseline)
    else:
        cmd.append("--peak-rss")
    if arm == "arena":
        if (fmt, channels) == ("png", "rgb"):
            env["EFFECTCRAFT_PNG_ARENA_HEADROOM"] = "1"
        env["EFFECTCRAFT_PNG_RGB_ARENA"] = "1"
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.perf_counter_ns()
    child = subprocess.run(cmd, env=env, capture_output=True)
    ns = time.perf_counter_ns() - start
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if child.returncode:
        status = json.loads(child.stdout or b"{}").get("memory", {}).get("status", "unknown")
        raise ValueError(f"{arm} refused or failed (exit {child.returncode}, {status})")
    reply = json.loads(child.stdout)
    mem = reply["memory"]
    expected = ("mimalloc", "within_limit") if arm == "mi" else ("system", "baseline")
    if ((mem["allocator"], mem["status"]) != expected or mem["telemetry_lost"]
            or mem["metric"] != "linux_process_vm_hwm" or not mem["peak_kib"]
            or (arm == "mi" and mem["system_peak_kib"] != baseline)):
        raise ValueError("unmatched memory receipt")
    timing = reply["rendered"][0]["timing"]
    outputs = sorted(dest.iterdir())
    if any(not p.is_file() or not p.stat().st_size or p.suffix != output.suffix for p in outputs):
        raise ValueError("unexpected or empty output")
    files = {p.name: digest(p) for p in outputs}
    if timing["frames"] <= 0 or len(files) != (timing["frames"] if fmt == "png" else 1):
        raise ValueError("missing output")
    hits = sum(map(int, re.findall(rb"png_rgb_arena hits=(\d+)", child.stderr)))
    receipts = re.findall(rb"^png_rgb_arena hits=\d+ idle_bytes=\d+ window_checks=(\d+) window_declines=(\d+)$",
                          child.stderr, re.MULTILINE)
    checks = sum(int(c) for c, _ in receipts)
    declines = sum(int(d) for _, d in receipts)
    if any(int(d) > int(c) for c, d in receipts):
        raise ValueError("invalid PNG arena receipt")
    return dict(window_checks=checks, window_declines=declines, ns=ns, kib=mem["peak_kib"], hits=hits, files=files,
                requested_png_headroom=env.get("EFFECTCRAFT_PNG_ARENA_HEADROOM") == "1",
                frames=timing["frames"], reused=timing.get("reused_frames", 0),
                minor_faults=after.ru_minflt - before.ru_minflt,
                major_faults=after.ru_majflt - before.ru_majflt)


def run_case(binaries, project, fmt, channels, repeats):
    series = {"cold": [], "iterative": []}
    frozen = digest(project)
    for i in range(repeats):
        with tempfile.TemporaryDirectory() as tmp:
            for regime, pairs in series.items():
                pair = {}
                for arm in ORDERS[i % len(ORDERS)]:
                    binary, sha = binaries["mi" if arm == "mi" else "stock"]
                    if digest(binary) != sha or digest(project) != frozen:
                        raise ValueError("binary or project changed")
                    pair[arm] = measure(binary, arm, pair.get("stock", {}).get("kib"),
                                        project, fmt, channels, Path(tmp) / arm,
                                        Path(tmp) / f"{regime}-{arm}")
                pairs.append(pair)
                print(json.dumps(dict(scene=project.stem, project_sha256=frozen, format=fmt,
                                      channels=channels, regime=regime, repeat=i, pair=pair)), flush=True)
                if pair["stock"]["files"] != series["cold"][0]["stock"]["files"]:
                    raise ValueError("stock changed across runs")
                verdict(pairs)
    return {k: verdict(v) for k, v in series.items()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", type=Path, help="frozen build manifest")
    parser.add_argument("projects", type=Path, nargs="+")
    parser.add_argument("--repeat", type=int, default=6)
    args = parser.parse_args()
    build = json.loads(args.build.read_text())
    if not re.fullmatch("[0-9a-f]{40}", build["commit"]) or args.repeat < 1:
        parser.error("require a full source SHA and positive repeats")
    binaries = {a: (args.build.parent / build[a]["file"], build[a]["sha256"])
                for a in ("stock", "mi")}
    if len({p.stem for p in args.projects}) != len(args.projects):
        parser.error("project names must be distinct")
    print(json.dumps({"build": build, "unmeasured": ["cuts-only", "HW"]}), flush=True)
    failed = False
    for project in args.projects:
        for fmt, channels in (("png", "rgb"), ("png", "rgba"), ("h264", "rgb")):
            row = dict(scene=project.stem, format=fmt, channels=channels)
            try:
                row["result"] = run_case(binaries, project, fmt, channels, args.repeat)
            except (ValueError, OSError, KeyError, TypeError, IndexError) as error:
                row["invalid"] = str(error)
                failed = True
            print(json.dumps(row), flush=True)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
