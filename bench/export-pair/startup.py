"""Cold one-frame export and external software trial overlap screen."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import shutil
from statistics import median
import sys
import subprocess
import tempfile
import time

from run import decode, digest, job_env


def launch(command, env):
    start = time.monotonic()
    with subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        spawned = time.monotonic()
        try:
            out, err = child.communicate(timeout=90)
        except BaseException:
            child.kill()
            child.communicate()
            raise
        if child.returncode:
            raise subprocess.CalledProcessError(child.returncode, command, out, err)
    return dict(spawn_s=spawned - start, process_s=time.monotonic() - start)


def sample(driver, helper, scene, size, mode, root, trial_frames=1):
    w, h = size
    env = job_env(4)
    with tempfile.TemporaryDirectory(dir=root) as work:
        raw = Path(work) / "picture.mov"
        movie = Path(work) / "delivery.mp4"
        render = [driver, scene, "raw", str(w), str(h), "1", raw]
        ffmpeg = [helper, "-nostdin", "-v", "error", "-filter_threads", "1"]
        encode = ["-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                  "-x265-params", "pools=none:frame-threads=1:log-level=error"]
        trial = [*ffmpeg, "-f", "lavfi", "-i", f"testsrc2=s={w}x{h}:r=30",
                 "-frames:v", str(trial_frames), *encode, "-f", "null", "-"]
        stages = {}
        start = time.monotonic()
        if mode == "parallel":
            # Independent files and processes. Join both even on failure.
            with ThreadPoolExecutor(max_workers=1) as pool:
                pending = pool.submit(launch, trial, env)
                stages["render"] = launch(render, env)
                stages["trial"] = pending.result()
        elif mode == "serial":
            stages["trial"] = launch(trial, env)
            stages["render"] = launch(render, env)
        else:
            stages["native"] = launch([driver, scene, "hevc", str(w), str(h), "1", movie], env)
        ready = time.monotonic() - start
        if mode != "native":
            stages["delivery"] = launch([*ffmpeg, "-i", raw, *encode, movie], env)
        wall = time.monotonic() - start
        _, hashes = decode(movie, size, "hevc", False)
        frame, = hashes
        return dict(scene=scene, size=size, mode=mode, stages=stages,
                    trial_frames=0 if mode == "native" else trial_frames,
                    ready_s=None if mode == "native" else ready, wall_s=wall,
                    bytes=movie.stat().st_size, frame=frame, sha256=digest(movie))


def reductions(pairs, clock):
    # Keep the denominator local to each serial/parallel pair.
    return [1 - pair["parallel"][clock] / pair["serial"][clock] for pair in pairs]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("driver", type=Path)
    parser.add_argument("--pairs", type=int, default=5)
    parser.add_argument("--trial-frames", type=int, choices=(1, 3), default=1)
    parser.add_argument("--native-only", action="store_true", help="skip the external trial and delivery")
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("need at least one pair")
    driver = args.driver.resolve(strict=True)
    helper = Path(shutil.which("ffmpeg") or parser.error("ffmpeg required"))
    inputs = dict(driver=digest(driver), helper=digest(helper))
    for scene, size in [("moving", (640, 360)), ("demo", (1920, 1080))]:
        seen = {}
        pairs = []
        for pair in range(args.pairs):
            pairs.append({})
            modes = [] if args.native_only else ["serial", "parallel"]
            if pair % 2:
                modes.reverse()
            for mode in ["native", *modes]:
                row = sample(driver, helper, scene, size, mode, None, args.trial_frames)
                pairs[-1][mode] = row
                key = mode == "native"
                if seen.setdefault(key, row["sha256"]) != row["sha256"]:
                    raise ValueError(f"{scene} {mode} changed output")
                print(json.dumps(dict(row, pair=pair, **inputs)), flush=True)
        if not args.native_only:
            for clock in ("ready_s", "wall_s"):
                savings = reductions(pairs, clock)
                print(f"{scene} {clock} paired reduction {median(savings):.1%} "
                      f"({min(savings):.1%} to {max(savings):.1%})", file=sys.stderr)


if __name__ == "__main__":
    main()
