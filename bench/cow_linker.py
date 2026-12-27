"""Probe CoW delivery against two immutable, fully muxed movies.

Run python3 bench/cow_linker.py previous.mov revision.mov. Output is private,
verified and discarded. No encoder, cache or publication policy is changed.
"""
import argparse
import errno
import json
import os
from pathlib import Path
import platform
import shutil
import sys
import tempfile
from time import perf_counter_ns

BLOCK = 4096
WINDOW = 1024 * 1024


def clone(previous, target):
    if sys.platform == "darwin":
        import ctypes

        api = ctypes.CDLL(None, use_errno=True)
        if api.clonefile(os.fsencode(previous), os.fsencode(target), 0):
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code))
        return "clonefile"
    if sys.platform == "linux" and platform.machine() in ("x86_64", "aarch64"):
        import fcntl

        # Linux _IOW(0x94, 9, int) on these two ABIs.
        with previous.open("rb") as source, target.open("xb") as out:
            fcntl.ioctl(out, getattr(fcntl, "FICLONE", 0x40049409), source.fileno())
        return "FICLONE"
    raise OSError(errno.ENOTSUP, "No native clone probe for this platform")


def dirty_ranges(old, new):
    """Coalesce adjacent unequal blocks within one bounded window."""
    if old == new:
        return
    start = None
    for offset in range(0, len(new), BLOCK):
        end = min(offset + BLOCK, len(new))
        if old[offset:end] != new[offset:end]:
            if start is None:
                start = offset
        elif start is not None:
            yield start, offset
            start = None
    if start is not None:
        yield start, len(new)


def patch(snapshot, revision, output):
    # Compare against the clone itself. No reliance on stale offsets, hashes
    # or equal file sizes. The dry run supplies the original and no output.
    size = dirty = runs = 0
    while new := revision.read(WINDOW):
        snapshot.seek(size)
        old = snapshot.read(len(new))
        for start, end in dirty_ranges(old, new):
            if output is not None:
                output.seek(size + start)
                output.write(new[start:end])
            dirty += end - start
            runs += 1
        size += len(new)
    if output is not None:
        output.truncate(size)
    return dict(size=size, dirty=dirty, reusable=size - dirty, runs=runs)


def shifted_bytes(old, new, delta, delivery=None):
    """Count dirty full blocks matching the old movie at the EOF displacement.

    Diagnostic only. A single insertion can shift an entire matching suffix
    by an unaligned amount that a range clone cannot normally represent.
    """
    if not delta and delivery is None:
        return 0
    recovered = offset = 0
    # Reuse the reference scan for verification, including both EOFs.
    while True:
        window = new.read(WINDOW)
        if delivery is not None and delivery.read(WINDOW) != window:
            raise ValueError("delivery differs from reference")
        if not window:
            break
        if not delta:
            continue
        old.seek(offset)
        same = old.read(len(window))
        start = offset - delta
        if start + len(window) > 0:
            old.seek(max(start, 0))
            skip = max(-start, 0)
            shifted = old.read(len(window) - skip)
            for pos in range(0, len(window) - BLOCK + 1, BLOCK):
                if pos < skip:
                    continue
                block = window[pos:pos + BLOCK]
                index = pos - skip
                if block != same[pos:pos + BLOCK] and block == shifted[index:index + BLOCK]:
                    recovered += BLOCK
        offset += len(window)
    return recovered


def write_bytes():
    """Linux task accounting, including allocation rounding, not device IO."""
    try:
        for line in Path("/proc/self/io").read_text().splitlines():
            if line.startswith("write_bytes:"):
                return int(line.split()[1])
    except OSError:
        pass
    return None


def version(path):
    info = path.stat()
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def probe(previous, revision, folder):
    inputs = version(previous), version(revision)
    with tempfile.TemporaryDirectory(dir=folder) as scratch:
        target = Path(scratch) / "delivery"
        before = write_bytes()
        start = perf_counter_ns()
        try:
            method = clone(previous, target)
        except OSError as error:
            # Never describe a full copy as a clone. Use a distinct new file
            # even if the failed ioctl left an empty destination behind.
            method = "copy"
            failure = error.errno
            target = Path(scratch) / "fallback"
            with revision.open("rb") as src, target.open("xb") as out:
                shutil.copyfileobj(src, out, WINDOW)
        else:
            with target.open("r+b") as out, revision.open("rb") as src:
                stats = patch(out, src, out)
        elapsed = perf_counter_ns() - start
        after = write_bytes()
        stats_io = after - before if before is not None and after is not None else None
        if method == "copy":
            with previous.open("rb") as old, revision.open("rb") as src:
                stats = patch(old, src, None)
            stats["clone_errno"] = failure
        delta = stats["size"] - previous.stat().st_size
        with previous.open("rb") as old, revision.open("rb") as new, target.open("rb") as actual:
            stats["shifted"] = shifted_bytes(old, new, delta, actual)
        if inputs != (version(previous), version(revision)):
            raise ValueError("input changed during delivery probe")
        return dict(stats, delta=delta, method=method, delivery_ns=elapsed, task_write_bytes=stats_io,
                    written=stats["size"] if method == "copy" else stats["dirty"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("revision", type=Path)
    parser.add_argument("--folder", type=Path, help="scratch volume, defaults to previous movie's folder")
    args = parser.parse_args()
    print(json.dumps(probe(args.previous, args.revision, args.folder or args.previous.parent)))
