"""Whole-export cost of the installed-font search, paired between two drivers on Linux.

The title-missing scene names a font nobody has, so its export searches every installed font
and then draws the same picture as title. "cold" drops the font files from the page cache first
(not their directory entries); "warm" reads them all first.
"""
import argparse
import json
import os
from pathlib import Path
from statistics import median
import sys

from run import measure

FONTS = Path("/usr/share/fonts")


def prepare(files, cold):
    for path in files:
        with path.open("rb") as f:
            if cold:
                os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
            else:
                while f.read(1 << 20):
                    pass


def order(arms, trial):
    return arms[::-1] if trial % 2 else arms


def summary(rows):
    """Medians per arm, and the paired whole-process change from before to after."""
    pairs = {}
    for row in rows:
        pairs.setdefault(row["trial"], {})[row["arm"]] = row["process_s"]
    cuts = [1 - p["after"] / p["before"] for p in pairs.values()]
    walls = {arm: median(p[arm] for p in pairs.values()) for arm in ("before", "after")}
    return dict(walls, cut=median(cuts), worst=min(cuts), best=max(cuts), pairs=len(cuts))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--trials", type=int, default=5)
    parser.add_argument("--frames", type=int, nargs="+", default=[1, 30])
    parser.add_argument("--scenes", nargs="+", default=["title-missing", "title"], choices=["title-missing", "title"])
    parser.add_argument("--caches", nargs="+", default=["cold", "warm"], choices=["cold", "warm"])
    args = parser.parse_args()
    files = [p for p in FONTS.rglob("*") if p.is_file()]
    arms = [("before", args.before.resolve(strict=True)), ("after", args.after.resolve(strict=True))]
    # Every run of a frame count must deliver the same file: neither the scene name nor the arm shows.
    delivered = {}
    for frames in args.frames:
        for cache in args.caches:
            for scene in args.scenes:
                rows = []
                for trial in range(args.trials):
                    for arm, driver in order(arms, trial):
                        prepare(files, cache == "cold")
                        row = measure(driver, (scene, "h264", 1920, 1080, frames), None, 4)
                        if delivered.setdefault(frames, row["file_sha256"]) != row["file_sha256"]:
                            raise ValueError(f"{scene} {arm} changed the delivered file")
                        rows.append(dict(row, arm=arm, trial=trial, cache=cache))
                        print(json.dumps(rows[-1]), flush=True)
                s = summary(rows)
                cpu = {arm: 1000 * median(r["cpu_s"] for r in rows if r["arm"] == arm) for arm in ("before", "after")}
                print(f"{scene} {frames}f {cache}: {1000 * s['before']:.0f} -> {1000 * s['after']:.0f} ms, paired cut "
                      f"{s['cut']:.1%} ({s['worst']:.1%} to {s['best']:.1%}, {s['pairs']} pairs), "
                      f"cpu {cpu['before']:.0f} -> {cpu['after']:.0f} ms", file=sys.stderr)


if __name__ == "__main__":
    main()
