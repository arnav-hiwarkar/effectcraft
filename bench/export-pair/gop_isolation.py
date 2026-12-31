"""Linux H75 diagnostic for the 96-frame VP9 investigation driver.

Stage gop_isolation.rs as described in its header.
Run python3 gop_isolation.py DRIVER G1_MP4 NEW_DIRECTORY. The driver takes
input and output paths, INTERVAL and optional TRACE_PACKET. NO_OVERLAP
serializes Cx::beside, ONE_WORKER caps each MP4 decoder. These are probes
in a scratch build only. Require actual branch, batch and decoder receipts
(see inspect_log), so a stock executable cannot be mistaken for a trial.

Hold decoder settings fixed when removing single-stream overlap. Separately
hold two-lane scheduling fixed when reducing decoder depth. Neither contrast
estimates the benefit of adding overlap to two lanes. Only compare whole
process times with off for admission. Traces never enter the timing sample.

Use a video-only all-intra H.264 MP4 (96 distinct 640x360 frames, 10 fps).
The new directory retains each child log, WebM and runs.jsonl. Times are
seconds and RSS is KiB. Reject shallow at either interval on median wall
or RSS regression, or below 1.30x paired median off/shallow. At interval 4
also reject any shallow job exceeding 115 feeds. No flag changes here.
"""
import argparse
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess
import time

import run

ARMS = {
    "off": {},
    "serial": {"NO_OVERLAP": "1"},
    "parallel": {"EFFECTCRAFT_GOP_RAM": "1"},
    "shallow": {"EFFECTCRAFT_GOP_RAM": "1", "ONE_WORKER": "1"},
}


def order(rep):
    # Reverse each block in full, including the off vs shallow comparison.
    return list(reversed(ARMS)) if rep % 2 else list(ARMS)


def inspect_log(log, arm, interval, trace):
    lanes = 2 if arm in ("parallel", "shallow") else 1
    fits = re.findall(r"^GOP RAM trial: .* lanes fit .*$", log, re.M)
    expected = [f"GOP RAM trial: 2 lanes fit {96 // interval} groups at 640x360"] if lanes == 2 else []
    if (re.findall(r"^gop_open .*", log, re.M) != [f"gop_open lanes={lanes} shards=false fresh=true"]
            or re.search("fallback|declin|serial movie|Taken from an earlier export|hardware encoding was not used", log, re.I)
            or fits != expected or ("GOP RAM trial:" in log) != (lanes == 2)
            or "built-in software encoder" not in log or "Software Rendering" not in log):
        raise ValueError("wrong route or declined job")
    opens = re.findall(r"^decoder_workers=(.*)$", log, re.M)
    # The input probe opens once before the job, then one open per lane.
    if len(opens) != lanes + 1:
        raise ValueError("missing decoder open")
    workers = set(map(int, opens))
    if len(workers) != 1 or min(workers) < 1 or (workers == {1}) != (arm == "shallow"):
        raise ValueError("unverified decoder workers")
    schedule = re.findall(r"^schedule=(.*)$", log, re.M)
    batches = re.findall(r"^lane_batch=(.*)$", log, re.M)
    if lanes == 1:
        if batches or schedule != ["beside" if arm == "off" else "serial"] * 48:
            raise ValueError("unverified overlap intervention")
    elif schedule or batches != ["2"] * 48:
        raise ValueError("two-lane batch did not fire")
    feeds, = map(int, re.findall(r"^decoded=(\d+) ", log, re.M))
    packets = re.findall(r"^cursor=(\d+) track=0 packet=(\d+) pts=-?\d+ target_pts=-?\d+$", log, re.M)
    if (feeds < 96 or len(packets) != (feeds if trace else 0)
            or len(packets) != len(re.findall(r"^cursor=", log, re.M))):
        raise ValueError("submission count or trace mode mismatch")
    repeats = None
    if trace:
        # Cursors can open in either order. On all-intra input each must
        # feed every packet in its own alternating groups, even with prefetch.
        by_cursor = {}
        for cursor, packet in packets:
            by_cursor.setdefault(cursor, set()).add(int(packet))
        coverage = list(by_cursor.values())
        # Frame requests within a batch can race. A backward seek may
        # resubmit packets on the same cursor. Count every feed for the gate.
        repeats = feeds - sum(map(len, coverage))
        if len(coverage) != lanes or set.union(*coverage) != set(range(96)):
            raise ValueError("missing cursor or packet")
        if lanes == 2:
            even = {i for i in range(96) if i // interval % 2 == 0}
            odd = set(range(96)) - even
            a, b = coverage
            if not ((even <= a and odd <= b) or (even <= b and odd <= a)):
                raise ValueError("incomplete alternating groups")
    size, = re.findall(r"^frames 96 bytes (\d+) wall ", log, re.M)
    timing, = re.findall(r"export took ([\d.]+) s for 96 frames .*rendering frames ([\d.]+) s, encoder ([\d.]+) s", log)
    wall, render, encode = map(float, timing)
    return dict(workers=workers.pop(), feeds=feeds, bytes=int(size), same_cursor_repeats=repeats,
                render=render, encode=encode, busy_minus_wall=render + encode - wall)


def measure(driver, source, root, interval, rep, arm):
    stem = root / f"{interval}-{rep}-{arm}"
    output = stem.with_suffix(".webm")
    env = dict(PATH=os.environ["PATH"], HOME=os.environ["HOME"], TMPDIR=str(root),
               RAYON_NUM_THREADS="2", INTERVAL=str(interval), **ARMS[arm])
    if rep == 0:
        env["TRACE_PACKET"] = "1"
    path = stem.with_suffix(".log")
    with path.open("x") as log:
        start = time.monotonic()
        with subprocess.Popen([driver, source, output], env=env, stdout=log, stderr=log) as child:
            _, status, usage = os.wait4(child.pid, 0)
            wall = time.monotonic() - start
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode:
                raise RuntimeError(f"{stem} exited {child.returncode}")
    row = inspect_log(path.read_text(), arm, interval, rep == 0)
    check_video(output, interval)
    _, frames = run.decode(output, (640, 360), "vp9", False)
    if len(frames) != 96 or len(set(frames)) != 96 or output.stat().st_size != row["bytes"]:
        raise ValueError(f"{stem} incomplete or frozen")
    return dict(**row, wall=wall, rss=run.peak_kib(usage), sha256=run.digest(output))


def check_video(path, interval=None):
    probe = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-show_entries",
        "stream=codec_name,width,height,time_base:frame=key_frame,pts", "-of", "json", path,
    ], timeout=60))
    stream, = probe["streams"]
    num, den = map(int, stream["time_base"].split("/"))
    expected = "h264" if interval is None else "vp9"
    if (min(num, den) <= 0
            or (stream["codec_name"], stream["width"], stream["height"]) != (expected, 640, 360)
            or len(probe["frames"]) != 96
            or any(f["key_frame"] != (i % (interval or 1) == 0) or f["pts"] * num * 10 != i * den
                   for i, f in enumerate(probe["frames"]))):
        raise ValueError(f"{path}: expected 96 {expected} frames at 640x360, 10 fps, interval {interval or 1}")


def summarize(blocks, interval):
    # Block zero proves packet coverage. Never time a traced run.
    if len(blocks) != 7 or any(set(block) != set(ARMS) for block in blocks):
        raise ValueError("incomplete experiment")
    rows = [row for block in blocks for row in block.values()]
    if len({row["sha256"] for row in rows}) != 1:
        raise ValueError("output differs from off")
    if len({block[a]["workers"] for block in blocks for a in ARMS if a != "shallow"}) != 1:
        raise ValueError("control worker drift")
    timed = blocks[1:]
    stats = {}
    for arm in ARMS:
        stats[arm] = {key: median(b[arm][key] for b in timed)
                      for key in ("wall", "rss", "feeds", "render", "encode", "busy_minus_wall")}
        stats[arm]["off_over_arm"] = median(b["off"]["wall"] / b[arm]["wall"] for b in timed)
    contrasts = {
        "serial_over_off": median(b["serial"]["wall"] / b["off"]["wall"] for b in timed),
        "parallel_over_shallow": median(b["parallel"]["wall"] / b["shallow"]["wall"] for b in timed),
    }
    reasons = []
    if interval == 4 and max(b["shallow"]["feeds"] for b in blocks) > 115:
        reasons.append("feeds")
    for key in ("wall", "rss"):
        if stats["shallow"][key] > stats["off"][key]:
            reasons.append(key)
    if stats["shallow"]["off_over_arm"] < 1.30:
        reasons.append("speedup")
    return dict(medians=stats, paired_wall_ratios=contrasts, shallow_rejections=reasons)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "source", "root"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    driver, source, root = args.driver.resolve(), args.source.resolve(), args.root.resolve()
    check_video(source)
    root.mkdir()
    identity = dict(driver=run.digest(driver), source=run.digest(source))
    results = {}
    with (root / "runs.jsonl").open("x") as log:
        print(json.dumps(identity), file=log, flush=True)
        for interval in (4, 48):
            blocks = []
            for rep in range(7):
                block = {}
                blocks.append(block)
                for arm in order(rep):
                    row = measure(driver, source, root, interval, rep, arm)
                    block[arm] = row
                    print(json.dumps(dict(interval=interval, rep=rep, arm=arm, **row)), file=log, flush=True)
                    if row["sha256"] != blocks[0]["off"]["sha256"]:
                        raise ValueError(f"byte mismatch at {interval}/{rep}/{arm}")
            results[interval] = summarize(blocks, interval)
    if identity != dict(driver=run.digest(driver), source=run.digest(source)):
        raise ValueError("driver or source changed")
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
