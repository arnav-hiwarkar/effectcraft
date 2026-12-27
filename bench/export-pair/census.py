"""Paired opt-in census. One binary, isolated defaults versus EFFECTCRAFT_TESSERA=1."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

import numpy as np

from run import cpu_metrics, digest, measure

SCENES = ("corners", "scroll", "scroll-odd", "scroll-half", "dense")


def check_transition(scene, previous, current, older=None):
    """Check all changed regions, including the vacated edge, on decoded RGB."""
    h, w, _ = previous.shape
    changed = np.any(previous != current, axis=2)
    density = float(changed.mean())
    if scene == "corners":
        y, x = np.nonzero(changed)
        if not len(y):
            raise ValueError("stationary corners")
        bbox = int(y.max() - y.min() + 1) * int(x.max() - x.min() + 1) / (w * h)
        cells = float(changed.reshape(h // 2, 2, w // 2, 2).any(axis=(1, 3)).mean())
        if bbox <= .80 or cells >= .01:
            raise ValueError(f"not scattered: box={bbox}, cells={cells}")
        # Both 32x32 squares move horizontally two pixels and uncover the old edge.
        for rows, cols in [(slice(0, 40), slice(0, 60)), (slice(-40, None), slice(-60, None))]:
            mask = changed[rows, cols]
            old, new = previous[rows, cols], current[rows, cols]
            bg = previous[0, 0]
            lost = np.all(new == bg, axis=2) & mask
            gained = np.all(old == bg, axis=2) & mask
            if lost.sum() != 64 or gained.sum() != 64:
                raise ValueError("missing leading or vacated edge")
        if changed.sum() != 256:
            raise ValueError("unexpected change outside moving edges")
        return dict(bbox=bbox, cells=cells, density=density)
    if scene == "dense":
        if density <= .95:
            raise ValueError(f"sparse dense control: {density}")
    elif scene == "scroll-half":
        if not density or any(np.array_equal(previous[s:], current[:-s]) for s in (2, 3)):
            raise ValueError("fractional motion snapped to integer")
        if older is not None and not np.array_equal(older[5:], current[:-5]):
            raise ValueError("two fractional steps failed to shift five rows")
    elif scene in ("scroll", "scroll-odd"):
        step = 2 if scene == "scroll" else 3
        if not np.array_equal(previous[step:], current[:-step]):
            raise ValueError(f"failed {step}-row translation")
        if any(np.array_equal(row, old) for row, old in zip(current[-step:], previous[-step:])):
            raise ValueError("stale entering strip")
    else:
        raise ValueError(scene)
    return dict(density=density)


def inspect_raw(movie, case, hashes):
    scene, _, w, h, n = case
    stats = []
    older = previous = None
    command = ["ffmpeg", "-v", "error", "-xerror", "-threads", "1", "-i", movie, "-map", "0:v:0",
               "-fps_mode", "passthrough", "-threads", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]
    with subprocess.Popen(command, stdout=subprocess.PIPE) as decoder:
        try:
            for i in range(n):
                data = decoder.stdout.read(w * h * 3)
                if len(data) != w * h * 3 or hashlib.sha256(data).hexdigest() != hashes[i]:
                    raise ValueError(f"raw frame identity failed at {i}")
                current = np.frombuffer(data, np.uint8).reshape(h, w, 3)
                if previous is not None:
                    try:
                        stats.append(check_transition(scene, previous, current, older))
                    except ValueError as err:
                        raise ValueError(f"transition ending at {i}: {err}") from err
                older, previous = previous, current
            if decoder.stdout.read(1) or decoder.wait(timeout=30):
                raise ValueError("unexpected extra frames or decode failure")
        finally:
            if decoder.poll() is None:
                decoder.kill()
    return dict(count=len(stats), ranges={k: [min(r[k] for r in stats), max(r[k] for r in stats)]
                                         for k in stats[0]})


def verify_output(row, reference):
    hashes = row["frames_sha256"]
    if any(a == b for a, b in zip(hashes, hashes[1:])):
        raise ValueError("unexpected repeated frame in continuous motion")
    if reference is not None:
        if row["video"] != reference["video"]:
            raise ValueError("stream metadata changed across arms or repetitions")
        changed = [i for i, (a, b) in enumerate(zip(hashes, reference["frames_sha256"], strict=True)) if a != b]
        if changed:
            raise ValueError(f"{len(changed)} decoded frames differ, first at {changed[0]}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--frames", type=int, nargs="+", choices=(60, 300), default=[60, 300])
    parser.add_argument("--scenes", choices=SCENES, nargs="+", default=SCENES)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--cpu", action="store_true", help="include process CPU milliseconds per frame")
    parser.add_argument("--with-h264", action="store_true", help="also compare native decoded H.264 frames")
    args = parser.parse_args()
    if min(args.repeat, args.threads) < 1:
        parser.error("expected positive threads and repeat")
    if len(set(args.frames)) != len(args.frames) or len(set(args.scenes)) != len(args.scenes):
        parser.error("each requested scene and duration must be unique")
    exe = args.binary.resolve(strict=True)
    sha = digest(exe)
    failed = False
    with args.results.open("x") as out:
        cases = [(s, codec, 640, 360, n) for n in args.frames for s in args.scenes
                 for codec in (("raw", "h264") if args.with_h264 else ("raw",))]
        for i, case in enumerate(cases):
            reference = None
            for rep in range(args.repeat):
                for enabled in ((False, True) if (i + rep) % 2 == 0 else (True, False)):
                    row = dict(case=case, rep=rep, binary=exe.name, sha256=sha, threads=args.threads,
                               tessera="1" if enabled else "unset", load=os.getloadavg())
                    try:
                        if digest(exe) != sha:
                            raise ValueError("binary changed during comparison")
                        row.update(measure(exe, case, args.results.parent, args.threads, tessera=enabled,
                                           inspect_raw=inspect_raw if case[1] == "raw" else None))
                        if args.cpu:
                            row.update(cpu_metrics(row))
                        verify_output(row, reference)
                        if reference is None:
                            reference = row
                    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as err:
                        row["error"] = str(err)
                        failed = True
                    print(json.dumps(row, allow_nan=False), file=out, flush=True)
                    print(*case, rep, row["tessera"], row.get("error", "recorded"), flush=True)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
