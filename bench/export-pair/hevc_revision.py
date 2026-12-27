"""H07 independent-shot screen. No native cache or continuous-encoder claim."""
import argparse
from fractions import Fraction
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time

from run import decode, digest, job_env

SEED = ("moving", "cards", "title", "footage", "adjust", "pre-blur")
EDITS = {
    "interior": SEED[:2] + ("exposed",) + SEED[3:],
    "boundary": SEED[:2] + ("exposed", "pre-echo") + SEED[4:],
    "global": ("title", "moving", "cards", "pre-echo", "exposed", "footage"),
}
SIZE, LENGTH = (320, 180), 6


def child(args, root):
    with subprocess.Popen(args, cwd=root, env=job_env(4), stdout=subprocess.DEVNULL) as proc:
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
        if proc.returncode:
            raise subprocess.CalledProcessError(proc.returncode, args)
        return usage.ru_maxrss


def export(binary, root, shots, label, seed=None):
    start = time.monotonic_ns()
    parts, peak, hits = [], 0, 0
    for i, scene in enumerate(shots):
        # Only same-position shots in this immutable, single-contract run.
        if seed and scene == SEED[i] and digest(root / seed[i][0]) == seed[i][1]:
            name = seed[i][0]
            hits += 1
        else:
            name = f"{label}-{i}.mp4"
            peak = max(peak, child([binary, scene, "hevc", *map(str, SIZE), str(LENGTH), name], root))
        parts.append(name)
    (root / "parts.txt").write_text("".join(f"file {p}\n" for p in parts))
    movie = root / f"{label}.mp4"
    peak = max(peak, child(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-f", "concat",
                            "-i", "parts.txt", "-c", "copy", movie], root))
    ns = time.monotonic_ns() - start
    return movie, parts, dict(ns=ns, peak_child_kib=peak, bytes=movie.stat().st_size,
                              sha256=digest(movie), reused_frames=hits * LENGTH)


def pictures(movie):
    info, frames = decode(movie, SIZE, "hevc", False)
    meta = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-show_entries", "stream=profile,time_base:packet=pts,dts,duration,flags",
        "-of", "json", movie]))
    stream, = meta["streams"]
    tick = Fraction(stream["time_base"]) * 30
    if (stream["profile"] != "Main" or info["pix_fmt"] != "yuv420p"
            or len(frames) != len(SEED) * LENGTH or len(meta["packets"]) != len(frames)):
        raise ValueError("wrong format or frame count")
    for i, packet in enumerate(meta["packets"]):
        if (packet["pts"] != packet["dts"] or packet["pts"] * tick != i
                or packet["duration"] * tick != 1 or (i % LENGTH == 0) != ("K" in packet["flags"])):
            raise ValueError(f"bad clock or sync at {i}")
    return frames


def verify_join(root, parts, joined):
    # Both arms use the same muxer. A shared splice error could pass pairwise equality.
    for i, part in enumerate(parts):
        _, frames = decode(root / part, SIZE, "hevc", False)
        if frames != joined[i * LENGTH:(i + 1) * LENGTH]:
            raise ValueError(f"joined decode differs from independent shot {i}")


def verify(shots, original, fresh, replay):
    if not len(original) == len(fresh) == len(replay) == len(shots) * LENGTH:
        raise ValueError("incomplete decode")
    for i, (a, b) in enumerate(zip(fresh, replay)):
        if a != b:
            raise ValueError(f"KILLED: frame {i} differs")
    for i, scene in enumerate(shots):
        span = slice(i * LENGTH, (i + 1) * LENGTH)
        if (scene == SEED[i]) != (original[span] == fresh[span]):
            raise ValueError(f"unexpected edit footprint at shot {i}")


def main(binary):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        movie, parts, cold = export(binary, root, SEED, "seed")
        original = pictures(movie)
        verify_join(root, parts, original)
        seed = [(p, digest(root / p)) for p in parts]
        print(json.dumps(dict(binary=digest(binary), seed=cold,
                              stored_bytes=sum((root / p).stat().st_size for p in parts))), flush=True)
        killed = False
        for name, shots in EDITS.items():
            ratios = []
            checked = set()
            for rep in range(5):
                rows, frames = {}, {}
                for arm in ("full", "reuse")[::(-1 if rep % 2 else 1)]:
                    movie, parts, rows[arm] = export(
                        binary, root, shots, f"{name}-{rep}-{arm}", seed if arm == "reuse" else None)
                    if arm == "full":
                        fresh_parts = parts
                    frames[arm] = pictures(movie)
                verify(shots, original, frames["full"], frames["reuse"])
                key = rows["full"]["sha256"]
                if key not in checked:
                    verify_join(root, fresh_parts, frames["full"])
                    checked.add(key)
                ratios.append(rows["full"]["ns"] / rows["reuse"]["ns"])
                print(json.dumps(dict(edit=name, pair=rep + 1, rows=rows, different_frames=0)), flush=True)
            speed = median(ratios)
            killed |= name != "global" and speed < 1.2
            print(json.dumps(dict(edit=name, median_speed=speed)), flush=True)
        return int(killed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    raise SystemExit(main(parser.parse_args().binary.resolve(strict=True)))
