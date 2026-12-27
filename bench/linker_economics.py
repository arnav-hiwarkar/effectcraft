"""Paired, video-only HEVC cut-cache screen. See linker_economics.md."""
import argparse
from fractions import Fraction
import hashlib
import json
from pathlib import Path
from statistics import median
import tempfile
import time

from x265_splice import cut_for_decode, ffmpeg, frame_hashes, require, run, verify_clock


def groups(count, cuts, interval):
    edges = [0, *cuts, count]
    require(interval > 0 and all(a < b for a, b in zip(edges, edges[1:])),
            "expected increasing internal cuts and positive interval")
    return [(i, min(i + interval, b)) for a, b in zip(edges, edges[1:])
            for i in range(a, b, interval)]


def key(raw, span, stride):
    a, b = span
    return hashlib.sha256(memoryview(raw)[a * stride:b * stride]).digest()


def dirty_model(before, after, old, spans, stride):
    # Only ordered picture identity, with a full cache and no evictions.
    prior = {key(before, span, stride) for span in old}
    misses = [(a, b) for a, b in spans if key(after, (a, b), stride) not in prior]
    frames = sum(b - a for a, b in misses)
    return dict(groups=len(spans), misses=len(misses), dirty_frames=frames,
                dirty_fraction=frames / spans[-1][1])


def screen(size, wall, revision):
    # Ratios are relative to continuous cold, including the MP4 mux.
    return [name for name, value, limit in [
        ("size", size, 1.03), ("cold_time", wall, 1.02), ("dirty_link", revision, .10)
    ] if value > limit]


def encode(work, opts, raw, starts, closed):
    source = work / "input.yuv"
    source.write_bytes(raw)
    video = work / "out.hevc"
    params = ("pools=none:frame-threads=1:wpp=0:info=0:bframes=0:scenecut=0:"
              f"keyint={opts.interval}:min-keyint=1:open-gop={int(not closed)}:repeat-headers=1")
    force = []
    if starts:
        force = ["-forced-idr", "1", "-force_key_frames",
                 "expr:" + "+".join(f"eq(n,{i})" for i in starts)]
    ffmpeg(work, "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f"{opts.width}x{opts.height}",
           "-framerate", "30", "-i", source, "-c:v", "libx265", "-preset", "ultrafast",
           "-qp", "27", "-x265-params", params, *force, video)
    source.unlink()
    return video


def mux(work, video):
    movie = work / "delivery.mp4"
    ffmpeg(work, "-r", "30", "-i", video, "-c:v", "copy", "-bsf:v",
           "setts=ts=N:duration=1:time_base=1/30", "-video_track_timescale", "30", movie)
    return movie


def cold(work, opts, raw, spans, closed):
    work.mkdir()
    begin = time.perf_counter()
    starts = [a for a, _ in spans] if closed else []
    video = encode(work, opts, raw, starts[1:], closed)
    movie = mux(work, video)
    elapsed = time.perf_counter() - begin
    return movie, elapsed


def split(movie, spans):
    return cut_for_decode(movie.parent, movie.with_name("out.hevc"),
                          [a for a, _ in spans], spans[-1][1])


def revise(work, opts, raw, spans, cache):
    work.mkdir()
    start = time.perf_counter()
    parts = []
    dirty = 0
    for a, b in spans:
        part = cache.get(key(raw, (a, b), opts.stride))
        if part is None:
            dirty += b - a
            folder = work / str(a)
            folder.mkdir()
            part = encode(folder, opts, memoryview(raw)[a * opts.stride:b * opts.stride], [], True)
        parts.append((part, b - a))
    linking = time.perf_counter()
    joined = work / "joined.hevc"
    with joined.open("wb") as out:
        for part, _ in parts:
            out.write(part.read_bytes())
    movie = mux(work, joined)
    return movie, parts, dirty, linking - start, time.perf_counter() - linking


def verify(movie, spans):
    data = run(movie.parent, "ffprobe", "-v", "error", "-show_entries",
               "stream=time_base,duration_ts:packet=pts,dts,duration,flags", "-of", "json", movie)
    info = json.loads(data.stdout)
    count = spans[-1][1]
    verify_clock(info, Fraction(30), count, count, [1] * count)
    require(all("K" in info["packets"][a]["flags"] for a, _ in spans), "missing sync point")
    frames = frame_hashes(movie.parent, movie)
    require(len(frames) == count, "wrong decoded length")
    return frames


def trial(work, opts, raw, spans, cache, reverse):
    arms = {}
    for closed in (reverse, not reverse):
        arms[closed] = cold(work / str(closed), opts, raw, spans, closed)
    base, baseline = arms[False]
    fresh, anchored = arms[True]
    linked, parts, dirty, lookup_encode, link = revise(work / "revision", opts, raw, spans, cache)
    verify(base, [(0, spans[-1][1])])
    reference = verify(fresh, spans)
    decoded = verify(linked, spans)
    errors = []
    if decoded != reference:
        errors.append("occupancy_decode")
    for (path, length), (a, b) in zip(parts, spans, strict=True):
        if length != b - a or frame_hashes(work, path) != decoded[a:b]:
            errors.append("independent_decode")
            break
    return dict(cold_s=baseline, anchored_s=anchored, lookup_encode_s=lookup_encode,
                link_s=link, dirty_frames=dirty, cold_bytes=base.stat().st_size,
                anchored_bytes=fresh.stat().st_size, linked_bytes=linked.stat().st_size,
                errors=errors)


def summarize(rows):
    size = median(max(r["anchored_bytes"], r["linked_bytes"]) / r["cold_bytes"] for r in rows)
    wall = median(r["anchored_s"] / r["cold_s"] for r in rows)
    revision = median((r["lookup_encode_s"] + r["link_s"]) / r["cold_s"] for r in rows)
    # A perfect mux cannot rescue a revision already over budget before linking.
    no_link = median(r["lookup_encode_s"] / r["cold_s"] for r in rows)
    link_only = median(r["link_s"] / r["cold_s"] for r in rows)
    kills = screen(size, wall, revision) + sorted({e for r in rows for e in r["errors"]})
    return dict(size_ratio=size, cold_ratio=wall, dirty_link_ratio=revision,
                zero_link_model_ratio=no_link, link_only_ratio=link_only,
                kills=kills, verdict="default-off" if kills else "screen-only")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arm in ("before", "after"):
        parser.add_argument(arm, type=Path)
        parser.add_argument(f"--{arm}-cuts", nargs="*", type=int, default=[])
    parser.add_argument("--width", type=int, required=True)
    parser.add_argument("--height", type=int, required=True)
    parser.add_argument("--interval", type=int, default=60)
    parser.add_argument("--pairs", type=int, default=5)
    parser.add_argument("--plan-only", action="store_true",
                        help="compare exact picture miss counts without running an encoder")
    opts = parser.parse_args()
    require(opts.pairs > 0 and all(n > 0 and n % 2 == 0 for n in (opts.width, opts.height)),
            "positive pair count and even positive dimensions required")
    opts.stride = opts.width * opts.height * 3 // 2
    before, after = opts.before.read_bytes(), opts.after.read_bytes()
    require(all(len(raw) % opts.stride == 0 for raw in (before, after)), "partial picture")
    old = groups(len(before) // opts.stride, opts.before_cuts, opts.interval)
    spans = groups(len(after) // opts.stride, opts.after_cuts, opts.interval)
    if opts.plan_only:
        fixed_old = groups(len(before) // opts.stride, [], opts.interval)
        fixed_new = groups(len(after) // opts.stride, [], opts.interval)
        print(json.dumps(dict(regime="modelled-picture-identity",
                              anchored=dirty_model(before, after, old, spans, opts.stride),
                              fixed=dirty_model(before, after, fixed_old, fixed_new, opts.stride),
                              new_edges_only=dirty_model(before, after, fixed_old, spans, opts.stride))))
        return
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        seed, _ = cold(work / "seed", opts, before, old, True)
        cache = {key(before, span, opts.stride): part
                 for span, (part, _) in zip(old, split(seed, old), strict=True)}
        rows = []
        for i in range(opts.pairs):
            with tempfile.TemporaryDirectory(dir=work) as pair:
                rows.append(trial(Path(pair), opts, after, spans, cache, bool(i % 2)))
        dirty = rows[0]["dirty_frames"]
        print(json.dumps(dict(width=opts.width, height=opts.height, interval=opts.interval,
                              before_cuts=opts.before_cuts, after_cuts=opts.after_cuts,
                              dirty_fraction=dirty / spans[-1][1],
                              ffmpeg=run(work, "ffmpeg", "-version").stdout.splitlines()[0],
                              before_sha256=hashlib.sha256(before).hexdigest(),
                              after_sha256=hashlib.sha256(after).hexdigest(),
                              frames=spans[-1][1], groups=len(spans), rows=rows,
                              **summarize(rows))))


if __name__ == "__main__":
    main()
