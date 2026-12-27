"""Opt-in Linux/glibc x86-64 memory experiments. Never changes host policy."""
import argparse
import json
import math
import mmap
import os
from pathlib import Path
import resource
import statistics
import subprocess
import sys
import time
import zlib

import run

LOADER = "/lib64/ld-linux-x86-64.so.2"
NT = "glibc.cpu.x86_non_temporal_threshold"
THP = "glibc.malloc.hugetlb"
# Below one 4K NV12 surface. Leave small copies in cache. THP=1 requests
# advice only, never MAP_HUGETLB or a reservation from the host pool.
ARMS = {"base": {}, "nt": {NT: 8388608}, "thp": {THP: 1},
        "both": {NT: 8388608, THP: 1}}
CASES = run.FULL + [(scene, "h264", 3840, 2160, 6) for scene in ("cards", "moving", "title")]


def settings(arm):
    knobs = ARMS["both" if arm == "pack" else "base" if arm == "gaps" else arm]
    return {"GLIBC_TUNABLES": ":".join(f"{k}={v}" for k, v in knobs.items()),
            "EFFECTCRAFT_TESSERA_SINK": "1",
            "EFFECTCRAFT_PLANAR_GAPS": str(int(arm in ("gaps", "pack")))}


def verify(exe):
    for arm, knobs in ARMS.items():
        env = dict(os.environ, **settings(arm))
        report = subprocess.check_output([LOADER, "--list-tunables"], env=env, text=True)
        values = {k: int(v.split()[0], 0) for k, _, v in
                  (line.partition(":") for line in report.splitlines()) if k in (NT, THP)}
        if len(values) != 2 or any(values[k] != v for k, v in knobs.items()):
            raise ValueError(f"unsupported glibc tunables: {values}")
        if arm == "base" and (values[NT] <= ARMS["nt"][NT] or values[THP]):
            raise ValueError(f"baseline already uses requested policy: {values}")
    if "libc.so.6" not in subprocess.check_output([LOADER, "--list", exe], text=True):
        raise ValueError("requires a dynamically linked glibc binary")


def arena(size, advise):
    region = mmap.mmap(-1, size, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
    if advise:
        try:
            region.madvise(mmap.MADV_HUGEPAGE)
        except (AttributeError, OSError, ValueError):
            return region, "fallback"
    return region, "requested" if advise else "default"


def copy_probe(arm):
    # Reuse a packed 4K arena. Include the cost of a full immediate reader
    # separately. These operations do not exercise the renderer.
    src = bytearray(b"abcd") * (3840 * 2160 * 3 // 8)
    region, advice = arena(len(src), THP in ARMS[arm])
    dst = memoryview(region)
    expected = zlib.crc32(src)
    result = {"advice": advice}
    for read in (False, True):
        samples = []
        for _ in range(13):
            start = time.perf_counter_ns()
            dst[:] = src
            if read and zlib.crc32(dst) != expected:
                raise ValueError("copy mismatch")
            samples.append(time.perf_counter_ns() - start)
        if dst != src:
            raise ValueError("copy mismatch")
        result["reader_ns" if read else "copy_ns"] = statistics.median(samples[1:])
    result["anon_huge_kib"] = next(int(s.split()[1]) for s in Path("/proc/self/smaps_rollup").read_text().splitlines()
                                   if s.startswith("AnonHugePages:"))
    result["rss_kib"] = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    print(json.dumps(result))


def score(pairs):
    ratios = []
    rss = []
    wall = []
    for base, trial in pairs:
        for r in (base, trial):
            if not (0 < r["render_s"] <= r["wall_s"] <= r["process_s"] < math.inf
                    and 0 < r["max_rss_kib"] < math.inf):
                raise ValueError("invalid timing or RSS")
        if any(base[k] != trial[k] for k in ("video", "frames_sha256", "file_sha256")):
            raise ValueError("output drift")
        ratios.append(base["render_s"] / trial["render_s"])
        wall.append(base["wall_s"] / trial["wall_s"])
        rss.append(trial["max_rss_kib"] / base["max_rss_kib"])
    return statistics.median(ratios), min(wall), max(rss)


def verdict(scores):
    if len(scores) != len(CASES):
        raise ValueError("incomplete corpus")
    speed = statistics.geometric_mean(s[0] for s in scores)
    worst = min(s[1] for s in scores)
    peak = max(s[2] for s in scores)
    return dict(render_speedup=speed, worst_wall_speedup=worst, peak_rss_ratio=peak,
                kill=speed < 1.10 or peak > 1.10 or worst < 1/1.02)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, nargs="?", help="export-pair binary, omit for copy probe")
    args = parser.parse_args()
    exe = args.binary.resolve(strict=True) if args.binary else sys.executable
    verify(exe)
    if not args.binary:
        for rep in range(5):
            for arm in list(ARMS)[::(-1)**rep]:
                data = subprocess.check_output([exe, __file__, "--worker", arm], env=dict(os.environ, **settings(arm)))
                print(json.dumps(dict(rep=rep, arm=arm, regime="iterative-copy", **json.loads(data))))
        return
    sha = run.digest(exe)
    for arm in ("nt", "thp", "both", "gaps", "pack"):
        scores = []
        for i, case in enumerate(CASES):
            pairs = []
            for rep in range(5):
                rows = {}
                for name in ("base", arm)[::(-1)**(rep + i)]:
                    row = run.measure(exe, case, None, 4, overrides=settings(name))
                    print(json.dumps(dict(case=case, sha256=sha, regime="cold-cpu", arm=name,
                                          comparison=arm, rep=rep, **row)), flush=True)
                    rows[name] = row
                pairs.append((rows["base"], rows[arm]))
            scores.append(score(pairs))
        if run.digest(exe) != sha:
            raise ValueError("binary changed during measurement")
        print(json.dumps(dict(arm=arm, **verdict(scores))))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--worker"]:
        copy_probe(sys.argv[2])
    else:
        main()
