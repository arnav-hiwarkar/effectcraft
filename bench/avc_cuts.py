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
ALIGNED = [(210, 360), (30, 180)]
TRIMMED = [(216, 360), (30, 180)]
# Dialogue, cutaway, return to speaker, then a second insert.
INTERCUT = [(4, 120), (248, 300), (127, 240), (312, 360)]
MONTAGE = [(n, n + 15) for n in range(0, GROUPS * FPS, 15)]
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


def eligibility(spans):
    """Whole-edit policy. A partial tail needs a different, untested bridge."""
    counts = census(spans)
    require(counts["total"], "empty edit")
    if any(end % FPS for _, end in spans):
        route = "refuse_tail"
    elif any(end - start < FPS for start, end in spans):
        route = "refuse_no_group"
    elif any(start % FPS for start, _ in spans):
        route = "experimental_bridge"
    else:
        route = "aligned"
    return dict(total=counts["total"], intact=counts["copied"], route=route)


def edit_mix():
    jobs = dict(intercut=INTERCUT, dialogue=[(8, 141), (171, 349)],
                selects=[(240, 330), (0, 150), (180, 240)],
                jump_cuts=[(4, 30), (43, 60), (76, 90), (100, 120)],
                montage=MONTAGE)
    rows = {name: eligibility(spans) for name, spans in jobs.items()}
    total = sum(row["total"] for row in rows.values())
    aligned = sum(row["intact"] for row in rows.values() if row["route"] == "aligned")
    bridge = sum(row["intact"] for row in rows.values()
                 if row["route"] == "experimental_bridge")
    return dict(jobs=rows, total=total, aligned_only=aligned, including_bridge=aligned + bridge)


def inspect(work, movie, count, groups=None):
    fields = ("stream=codec_name,width,height,pix_fmt,color_range,color_space,color_transfer,"
              "color_primaries,extradata_hash,time_base,duration_ts:"
              "packet=pts,dts,duration,flags,data_hash")
    data = json.loads(run(work, "ffprobe", "-v", "error", "-show_entries", fields,
                          "-show_data_hash", "sha256", "-of", "json", movie).stdout)
    verify_clock(data, FPS, count, count, [1] * count)
    for index in range(0, count, FPS) if groups is None else groups:
        require("K" in data["packets"][index]["flags"], "missing group start")
    entry, = data["streams"]
    entry.pop("duration_ts")
    require(entry.get("extradata_hash") and entry["codec_name"] == "h264", "missing AVC config")
    return entry, [packet["data_hash"] for packet in data["packets"]]


def admit(expected, actual):
    require(expected == actual, "sample description mismatch")


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def recipe(spans):
    """Read from sync points, then drop unwanted frames in the decoded arm."""
    lines, keep = [], []
    offset = 0
    for start, end in spans:
        sync = start - start % FPS
        lines.extend(["file source.mp4", f"inpoint {sync // FPS}", f"outpoint {end // FPS}"])
        keep.append(f"between(n,{offset + start - sync},{offset + end - sync - 1})")
        offset += end - sync
    return lines, "select='" + "+".join(keep) + "',setpts=N/FRAME_RATE/TB"


def deliver(work, name, spans, entry, original, *, transform="null"):
    start = perf_counter()
    route = eligibility(spans)["route"]
    require(not route.startswith("refuse"), route)
    movie = work / f"{name}.mp4"
    if name == "fresh":
        lines, filters = recipe(spans)
        args = ("-vf", f"{filters},{transform}", *ENCODE)
    else:
        require(transform == "null", "picture transform")
        require(digest(work / "source.mp4") == original, "source changed")
        lines = []
        for i, (first, end) in enumerate(spans):
            group, trim = divmod(first, FPS)
            if trim:
                head = f"head{i}.mp4"
                ffmpeg(work, "-y", "-ss", str(group), "-i", "source.mp4",
                       "-vf", f"trim=start_frame={trim}:end_frame={FPS},setpts=PTS-STARTPTS",
                       *ENCODE, head)
                actual, _ = inspect(work, head, FPS - trim)
                admit(entry, actual)
                lines.append(f"file {head}")
                group += 1
            lines.extend(["file source.mp4", f"inpoint {group}", f"outpoint {end // FPS}"])
        args = ("-c:v", "copy")
    (work / "edit.txt").write_text("\n".join(lines) + "\n")
    ffmpeg(work, *CONCAT, *args, movie)
    return movie, perf_counter() - start


def verify(work, movie, entry, packets, pictures, spans):
    expected, copied, seeks, groups = [], [], set(), []
    for i, (start, end) in enumerate(spans):
        seeks.add(len(expected))
        head = -start % FPS
        if head:
            groups.append(len(expected))
            frames = frame_hashes(work, f"head{i}.mp4")
            require(len(frames) == head, "head length changed")
            expected.extend(frames)
        offset = len(expected)
        seeks.add(offset)
        groups.extend(range(offset, offset + end - start - head, FPS))
        copied.extend(enumerate(range(start + head, end), offset))
        expected.extend(pictures[start + head:end])
    actual, hashes = inspect(work, movie, len(expected), groups)
    admit(entry, actual)
    require(frame_hashes(work, movie) == expected, "joined pictures changed")
    require(all(hashes[j] == packets[n] for j, n in copied), "copied packets changed")
    for index in sorted(seeks):
        seek = ffmpeg(work, "-ss", str(index / FPS), "-i", movie, "-frames:v", "1",
                      "-f", "framehash", "-")
        require(seek.stdout.strip().endswith(expected[index]), "independent seek differs")
    return len(copied)


def seam_psnr(work, spans, movie):
    lines, filters = recipe(spans)
    (work / "edit.txt").write_text("\n".join(lines) + "\n")
    ffmpeg(work, *CONCAT, "-i", movie, "-filter_complex",
           f"[0:v]{filters}[ref];[1:v][ref]psnr=stats_file=quality.txt:shortest=1",
           "-f", "null", "-")
    lines = (work / "quality.txt").read_text().splitlines()
    require(len(lines) == census(spans)["total"], "incomplete seam comparison")
    scores = [float(line.split("psnr_avg:")[1].split()[0]) for line in lines]
    offset = 0
    for start, end in spans:
        head = -start % FPS
        if head:
            yield scores[offset:offset + head + 1]
        offset += end - start


def screen(work, spans, entry, original, packets, pictures):
    rows = []
    for i in range(3):
        row = {}
        for name in (("fresh", "copy") if i % 2 == 0 else ("copy", "fresh")):
            movie, row[name] = deliver(work, name, spans, entry, original)
            row[name + "_bytes"] = movie.stat().st_size
            if name == "copy":
                row["verified_copied"] = verify(work, movie, entry, packets, pictures, spans)
            else:
                inspect(work, movie, census(spans)["total"])
        if i == 0 and any(start % FPS for start, _ in spans):
            losses = []
            for fresh, linked in zip(seam_psnr(work, spans, "fresh.mp4"),
                                     seam_psnr(work, spans, "copy.mp4"), strict=True):
                require(all(math.isfinite(v) for v in fresh), "invalid reference score")
                require(all(math.isfinite(v) for v in linked[:-1]) and linked[-1] == math.inf,
                        "unexpected bridge or first copied picture score")
                losses.append(max(a - b for a, b in zip(fresh, linked, strict=True)))
            row["seam_losses_db"] = losses
            row["max_seam_loss_db"] = max(losses)
        for name in ("fresh", "copy"):
            (work / f"{name}.mp4").unlink()
        rows.append(row)
    return dict(pairs=rows, speedup=median(r["fresh"] / r["copy"] for r in rows))


def phase_census():
    """Shift each edit as a unit, preserving shot lengths, gaps and reuse."""
    edits = {
        "selects": [(240, 330), (0, 150), (180, 240)],
        "cutaways": [(0, 90), (240, 270), (90, 180), (300, 330), (180, 240)],
        "replay": [(34, 154), (94, 154), (214, 304)],
        "dialogue": [(8, 141), (171, 319)],
        "ripple_trim": [(0, 90), (121, 240), (270, 330)],
        "beat_montage": [(n, n + 15) for n in range(0, 330, 15)],
        "jump_cuts": [(4, 30), (43, 60), (76, 90), (100, 120)],
    }
    jobs = {}
    for name, shots in edits.items():
        for phase in range(FPS):
            spans = [(a + phase, b + phase) for a, b in shots]
            row = eligibility(spans)
            if row["route"] == "experimental_bridge":
                row["route"] = "refuse_bridge_quality"
            jobs[f"{name}_{phase}"] = dict(spans=spans, **row)
    return jobs


def screen_corpus(work, entry, original, packets, pictures):
    jobs = phase_census()
    admitted = 0
    for row in jobs.values():
        if row["route"] != "aligned":
            continue
        result = screen(work, row["spans"], entry, original, packets, pictures)
        require(all(pair["verified_copied"] == row["total"] for pair in result["pairs"]),
                "incomplete aligned delivery")
        row.update(result)
        admitted += row["total"]
    return dict(jobs=jobs, admitted_frames=admitted,
                total_frames=sum(row["total"] for row in jobs.values()),
                intact_frames=sum(row["intact"] for row in jobs.values()))


def main(work, size, corpus=False):
    start = perf_counter()
    ffmpeg(work, "-f", "lavfi", "-i", f"testsrc2=size={size}:rate={FPS}",
           "-frames:v", str(FPS * GROUPS), *ENCODE, "source.mp4")
    entry, packets = inspect(work, "source.mp4", FPS * GROUPS)
    original = digest(work / "source.mp4")
    capture = perf_counter() - start
    pictures = frame_hashes(work, "source.mp4")
    require(len(pictures) == len(packets), "source decode count")
    result = dict(size=size, capture_s=capture)
    if corpus:
        result["phase_census"] = screen_corpus(work, entry, original, packets, pictures)
    else:
        result.update(short=census(MONTAGE), modelled_mix=edit_mix())
        for name, spans in (("aligned", ALIGNED), ("trimmed", TRIMMED), ("intercut", INTERCUT)):
            result[name] = census(spans)
            result[name].update(screen(work, spans, entry, original, packets, pictures))
        loss = max(result[key]["pairs"][0]["max_seam_loss_db"] for key in ("trimmed", "intercut"))
        result["bridge_quality_veto"] = loss > 0.5
    if sys.platform == "linux":
        import resource
        result["max_child_rss_kib"] = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", choices=["160x90", "960x540"], default="960x540")
    parser.add_argument("--phase-census", action="store_true",
                        help="time only whole aligned edits across all capture phases")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        main(Path(directory), args.size, args.phase_census)
