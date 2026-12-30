"""Compare fresh HEVC processes across a 60-frame GOP and a 13-frame tail."""
import argparse
import json
from pathlib import Path

import run

FLAG = "EFFECTCRAFT_GOP_SHARDS"


def collect(exe, path, control=False):
    case = ("gop-motion", "hevc" if control else "hevc-cq", 128, 96, 73)
    sha = run.digest(exe)
    reference = None
    with path.open("x") as log:
        for rep, order in enumerate(((None, "0", "1"), ("1", "0", None))):
            for flag in order:
                overrides = {} if flag is None else {FLAG: flag}
                row = run.measure(exe, case, path.parent, 2, overrides=overrides)
                row.update(case=case, rep=rep, shards=flag, threads=2, sha256=sha)
                print(json.dumps(row), file=log, flush=True)
                if len(set(row["frames_sha256"][60:])) < 2:
                    raise ValueError(f"rep={rep} shards={flag} frozen GOP tail")
                if reference is None:
                    reference = row
                for key in ("video", "frames_sha256", "file_sha256"):
                    if row[key] != reference[key]:
                        raise ValueError(f"rep={rep} shards={flag} changed {key}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("log", type=Path)
    parser.add_argument("--control", action="store_true", help="serial bitrate negative control")
    args = parser.parse_args()
    collect(args.exe.resolve(), args.log, args.control)
