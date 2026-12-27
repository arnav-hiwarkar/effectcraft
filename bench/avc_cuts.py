"""Offline H08 screen. Only movies generated in this private run are donors."""
import argparse
import hashlib
import json
import math
import sys
from pathlib import Path
from statistics import median
import tempfile
from time import perf_counter

from x265_splice import ffmpeg, frame_hashes, require, run, verify_clock

FPS = 30
GROUPS = 12
# Reorder two halves, dropping the first second of each.
CUTS = [(7, 12), (1, 6)]
ENCODE = ("-c:v", "libx264", "-threads", "1", "-preset", "veryfast", "-crf", "18",
          "-g", str(FPS), "-bf", "0", "-sc_threshold", "0", "-colorspace", "bt709",
          "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv")
CONCAT = ("-f", "concat", "-auto_convert", "0", "-i", "edit.txt")


def census(spans):
    """Count intact one-second groups in half-open presentation frame ranges."""
    copied = total = 0
    for start, end in spans:
        require(0 <= start < end <= GROUPS * FPS, "outside capture")
        total += end - start
        copied += max(0, end // FPS - (start + FPS - 1) // FPS) * FPS
    return dict(copied=copied, total=total)


def inspect(work, movie, count, head=0):
    fields = ("stream=codec_name,width,height,pix_fmt,color_range,color_space,color_transfer,"
              "color_primaries,extradata_hash,time_base,duration_ts:"
              "packet=pts,dts,duration,flags,data_hash")
    data = json.loads(run(work, "ffprobe", "-v", "error", "-show_entries", fields,
                          "-show_data_hash", "sha256", "-of", "json", movie).stdout)
    verify_clock(data, FPS, count, count, [1] * count)
    for packet in data["packets"][head::FPS]:
        require("K" in packet["flags"], "missing group start")
    entry, = data["streams"]
    entry.pop("duration_ts")
    require(entry.get("extradata_hash") and entry["codec_name"] == "h264", "missing AVC config")
    return entry, [packet["data_hash"] for packet in data["packets"]]


def admit(expected, actual):
    require(expected == actual, "sample description mismatch")


def edit(work, head=False):
    lines = ["file head.mp4"] if head else []
    for i, (start, end) in enumerate(CUTS):
        start += int(head and i == 0)
        lines.extend(["file source.mp4", f"inpoint {start}", f"outpoint {end}"])
    (work / "edit.txt").write_text("\n".join(lines) + "\n")


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def deliver(work, name, trim, entry, original, *, transform="null"):
    start = perf_counter()
    movie = work / f"{name}.mp4"
    if name == "fresh":
        edit(work)
        ffmpeg(work, *CONCAT, "-vf", f"trim=start_frame={trim},setpts=PTS-STARTPTS,{transform}",
               *ENCODE, movie)
    else:
        require(transform == "null", "picture transform")
        require(digest(work / "source.mp4") == original, "source changed")
        if trim:
            # Encode only the remainder of the first GOP. Never rewrite headers.
            ffmpeg(work, "-y", "-ss", str(CUTS[0][0]), "-i", "source.mp4",
                   "-vf", f"trim=start_frame={trim}:end_frame={FPS},setpts=PTS-STARTPTS",
                   *ENCODE, "head.mp4")
            head, _ = inspect(work, "head.mp4", FPS - trim)
            admit(entry, head)
        edit(work, bool(trim))
        ffmpeg(work, *CONCAT, "-c:v", "copy", movie)
    return movie, perf_counter() - start


def verify(work, movie, entry, packets, pictures, trim):
    # The short first group shifts all later sync positions.
    head = FPS - trim if trim else 0
    count = len(pictures) - trim
    actual, hashes = inspect(work, movie, count, head)
    admit(entry, actual)
    decoded = frame_hashes(work, movie)
    require(len(decoded) == count and decoded[head:] == pictures[trim + head:],
            "copied pictures changed")
    require(hashes[head:] == packets[trim + head:], "copied packets changed")
    if head:
        require(decoded[:head] == frame_hashes(work, "head.mp4"), "head decode changed")
    for index in (head, (CUTS[0][1] - CUTS[0][0]) * FPS - trim):
        seek = ffmpeg(work, "-ss", str(index / FPS), "-i", movie, "-frames:v", "1",
                      "-f", "framehash", "-")
        require(seek.stdout.strip().endswith(decoded[index]), "independent seek differs")


def seam_psnr(work, trim, movie):
    # Both arms compared to the same decoded donor, including the first
    # copied frame. Force a common clock before framesync.
    edit(work)
    stop = FPS - trim + 1
    ffmpeg(work, *CONCAT, "-i", movie, "-filter_complex",
           f"[0:v]trim=start_frame={trim}:end_frame={FPS + 1},setpts=PTS-STARTPTS[ref];"
           f"[1:v]trim=end_frame={stop},setpts=PTS-STARTPTS[out];"
           "[out][ref]psnr=stats_file=quality.txt:shortest=1", "-f", "null", "-")
    lines = (work / "quality.txt").read_text().splitlines()
    require(len(lines) == stop, "incomplete seam comparison")
    return [float(line.split("psnr_avg:")[1].split()[0]) for line in lines]


def screen(work, trim, entry, original, packets, pictures):
    rows = []
    for i in range(3):
        row = {}
        for name in (("fresh", "copy") if i % 2 == 0 else ("copy", "fresh")):
            movie, row[name] = deliver(work, name, trim, entry, original)
            row[name + "_bytes"] = movie.stat().st_size
            if name == "copy":
                verify(work, movie, entry, packets, pictures, trim)
            else:
                inspect(work, movie, len(pictures) - trim)
        if trim and i == 0:
            fresh = seam_psnr(work, trim, "fresh.mp4")
            linked = seam_psnr(work, trim, "copy.mp4")
            require(all(math.isfinite(v) for v in fresh), "invalid reference score")
            require(all(math.isfinite(v) for v in linked[:-1]) and linked[-1] == math.inf,
                    "unexpected bridge or first copied picture score")
            row["max_seam_loss_db"] = max(a - b for a, b in zip(fresh, linked, strict=True))
        for name in ("fresh", "copy"):
            (work / f"{name}.mp4").unlink()
        rows.append(row)
    return dict(pairs=rows, speedup=median(r["fresh"] / r["copy"] for r in rows))


def main(work, size):
    start = perf_counter()
    ffmpeg(work, "-f", "lavfi", "-i", f"testsrc2=size={size}:rate={FPS}",
           "-frames:v", str(FPS * GROUPS), *ENCODE, "source.mp4")
    entry, packets = inspect(work, "source.mp4", FPS * GROUPS)
    original = digest(work / "source.mp4")
    capture = perf_counter() - start
    pictures = frame_hashes(work, "source.mp4")
    require(len(pictures) == len(packets), "source decode count")
    indices = [n for a, b in CUTS for n in range(a * FPS, b * FPS)]
    aligned = [(a * FPS, b * FPS) for a, b in CUTS]
    trimmed = [(aligned[0][0] + 6, aligned[0][1]), aligned[1]]
    short = [(n, n + 15) for n in range(0, GROUPS * FPS, 15)]
    result = dict(size=size, capture_s=capture, aligned=census(aligned), trimmed=census(trimmed),
                  short=census(short))
    for name, trim in (("aligned", 0), ("trimmed", 6)):
        result[name].update(screen(work, trim, entry, original,
                                   [packets[i] for i in indices], [pictures[i] for i in indices]))
    if sys.platform == "linux":
        import resource
        result["max_child_rss_kib"] = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    loss = result["trimmed"]["pairs"][0]["max_seam_loss_db"]
    result["bridge_quality_veto"] = loss > 0.5
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", choices=["160x90", "960x540"], default="960x540")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        main(Path(directory), args.size)
