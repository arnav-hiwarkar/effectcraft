"""H08 whole-delivery screen: shipped release, fresh export and retained AVC cuts."""
import argparse
import json
import math
from pathlib import Path
from statistics import geometric_mean, median
import subprocess
import tempfile
from time import perf_counter

from avc_cuts import admit
from x265_splice import ffmpeg, frame_hashes, require, run

FPS, SECONDS = 30, 12
# Generated here. Fine detail with grain, flat graphics, and a mostly held card.
SCENES = {
    "grain": "mandelbrot=size={size}:rate=30:start_scale=0.2:end_scale=0.02,noise=alls=12:allf=t",
    "graphics": "testsrc2=size={size}:rate=30",
    "card": "smptebars=size={size}:rate=30[a];color=orange:size=96x48:rate=30[b];"
            "[a][b]overlay=x=mod(t*40\\,W):y=H/3",
}
# Source frame ranges. Head phase decides reuse, so keep on-grid and off-grid cuts.
EDITS = {
    "trim": [(0, 247)],
    "selects": [(240, 330), (0, 150), (180, 240)],
    "cutaways": [(0, 95), (240, 268), (120, 187), (300, 341)],
    "dialogue": [(8, 141), (171, 349)],
    "jump_cuts": [(4, 30), (43, 60), (76, 90), (100, 120)],
    "montage": [(n, n + 15) for n in range(7, 337, 15)],
}


def bitstream(work, movie, count):
    """Packets in decode order plus the encoder's sample description."""
    data = json.loads(run(work, "ffprobe", "-v", "error", "-show_entries",
                          "stream=codec_name,width,height,pix_fmt,color_range,color_space,"
                          "color_transfer,color_primaries,extradata_hash,time_base:"
                          "packet=pts,dts,duration,flags,data_hash",
                          "-show_data_hash", "sha256", "-of", "json", movie).stdout)
    entry, = data["streams"]
    packets = data["packets"]
    require(len(packets) == count, "wrong sample count")
    first = min(p["pts"] for p in packets)
    step = packets[0]["duration"]
    require(sorted(p["pts"] - first for p in packets) == [i * step for i in range(count)],
            "display clock has a gap")
    require(all(b["dts"] - a["dts"] == step for a, b in zip(packets, packets[1:])),
            "decode clock has a gap")
    return entry, [p["data_hash"] for p in packets], ["K" in p["flags"] for p in packets]


def psnr(work, movie, donor, indices):
    """Per-frame luma PSNR against the donor pictures the edit selected."""
    log = work / "psnr.txt"
    spans, start = [], 0
    for i in range(1, len(indices) + 1):
        if i == len(indices) or indices[i] != indices[i - 1] + 1:
            spans.append((indices[start], indices[i - 1] + 1))
            start = i
    split = f"[1:v]split={len(spans)}" + "".join(f"[s{i}]" for i in range(len(spans)))
    trims = ";".join(f"[s{i}]trim=start_frame={a}:end_frame={b},setpts=PTS-STARTPTS[t{i}]"
                     for i, (a, b) in enumerate(spans))
    join = "".join(f"[t{i}]" for i in range(len(spans))) + f"concat=n={len(spans)}[ref]"
    ffmpeg(work, "-i", movie, "-i", donor, "-filter_complex",
           f"{split};{trims};{join};[0:v]settb=1/{FPS},setpts=N[a];"
           f"[ref]settb=1/{FPS},setpts=N[b];[a][b]psnr=stats_file={log.name}",
           "-f", "null", "-")
    rows = [float(line.split("psnr_y:")[1].split()[0]) for line in log.read_text().splitlines()]
    require(len(rows) == len(indices), "incomplete quality comparison")
    return rows


def verify(work, movie, donor, indices, receipt):
    """Copied samples must be the donor's own, and must decode to its pictures."""
    entry, packets, sync = bitstream(work, movie, len(indices))
    admit(donor["entry"], entry)
    copied = [i for i, n in enumerate(indices) if packets[i] == donor["packets"][n]]
    require(len(copied) == receipt, f"receipt says {receipt}, stream has {len(copied)}")
    shown = frame_hashes(work, movie)
    require(all(shown[i] == donor["pictures"][indices[i]] for i in copied),
            "copied picture changed")
    # Seek to every sync sample with a decoder that saw nothing earlier.
    for i in [i for i, key in enumerate(sync) if key]:
        out = ffmpeg(work, "-ss", str(i / FPS), "-i", movie, "-frames:v", "1", "-f",
                     "framehash", "-").stdout
        require(out.strip().endswith(shown[i]), "seek differs from linear decode")
    return copied


def released(work, cli, project, count):
    start = perf_counter()
    subprocess.run([cli, "render", "--queue", "--project", project], cwd=work, check=True,
                   stdin=subprocess.DEVNULL, capture_output=True, timeout=600)
    elapsed = perf_counter() - start
    movie = project.with_name(project.stem + "-released.mp4")
    bitstream(work, movie, count)
    return movie, elapsed


def startup(work, cli, project):
    """Release launch and project load, which the in-process arms do not pay."""
    start = perf_counter()
    subprocess.run([cli, "info", "--project", project], cwd=work, check=True,
                   stdin=subprocess.DEVNULL, capture_output=True, timeout=600)
    return perf_counter() - start


def screen(work, args, scene):
    master = work / f"{scene}.mp4"
    ffmpeg(work, "-f", "lavfi", "-i", SCENES[scene].format(size=args.size), "-frames:v",
           str(FPS * SECONDS), "-c:v", "libx264", "-preset", "veryfast", "-crf", "12",
           "-pix_fmt", "yuv420p", "-colorspace", "bt709", "-color_primaries", "bt709",
           "-color_trc", "bt709", "-color_range", "tv", master)
    out = work / f"{scene}-out"
    edits = {name: EDITS[name] for name in args.edits}
    text = [f"{name}=" + ",".join(f"{a}-{b}" for a, b in spans) for name, spans in edits.items()]
    lines = run(work, args.native, master, out, args.preset, str(args.group), str(args.pairs), *text)
    receipts = [json.loads(line) for line in lines.stdout.splitlines() if line.startswith("{")]
    capture, receipts = receipts[0], receipts[1:]
    movie = out / "donor.mp4"
    entry, packets, _ = bitstream(work, movie, FPS * SECONDS)
    donor = dict(entry=entry, packets=packets, pictures=frame_hashes(work, movie))
    jobs = {}
    for name, spans in edits.items():
        indices = [i for a, b in spans for i in range(a, b)]
        mine = [r for r in receipts if r["edit"] == name]
        copy = [r for r in mine if r["arm"] == "copy"]
        require(all(r["frames"] == len(indices) for r in mine), "wrong edit length")
        old = [released(work, args.release, out / f"{name}.ecproj", len(indices))
               for _ in range(args.pairs)]
        job = dict(route=copy[0]["route"], frames=len(indices), copied=copy[0]["copied"],
                   released_s=[s for _, s in old],
                   fresh_s=[r["seconds"] for r in mine if r["arm"] == "fresh"],
                   copy_s=[r["seconds"] for r in copy],
                   bytes=dict(released=old[-1][0].stat().st_size,
                              fresh=next(r["bytes"] for r in mine if r["arm"] == "fresh"),
                              copy=copy[0]["bytes"]))
        launch = median(startup(work, args.release, out / f"{name}.ecproj") for _ in range(3))
        cut = out / f"{name}-copy.mp4"
        copied = set(verify(work, cut, donor, indices, copy[0]["copied"]))
        scores = {arm: psnr(work, path, movie, indices) for arm, path in
                  dict(fresh=out / f"{name}-fresh.mp4", copy=cut, released=old[-1][0]).items()}
        redone = [i for i in range(len(indices)) if i not in copied]
        require(all(scores["copy"][i] == math.inf for i in copied), "copied frame is not exact")
        # Compare like with like: both arms encode the same decoded donor picture.
        loss = [scores["released"][i] - scores["copy"][i] for i in redone]
        job.update(worst_redone_loss_db=max(loss, default=None),
                   median_redone_loss_db=median(loss) if loss else None,
                   released_mean_db=sum(scores["released"]) / len(indices),
                   launch_s=launch,
                   vs_released=(median(job["released_s"]) - launch) / median(job["copy_s"]),
                   vs_fresh=median(job["fresh_s"]) / median(job["copy_s"]))
        jobs[name] = job
    return dict(capture_s=capture["seconds"], donor_bytes=capture["bytes"], jobs=jobs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("native", type=Path, help="built cut_delivery example")
    parser.add_argument("release", type=Path, help="released effectcraft-cli")
    parser.add_argument("--size", default="640x360")
    parser.add_argument("--preset", choices=["speed", "balanced"], default="balanced")
    parser.add_argument("--group", type=int, default=60)
    parser.add_argument("--pairs", type=int, default=3)
    parser.add_argument("--scenes", nargs="+", choices=SCENES, default=list(SCENES))
    parser.add_argument("--edits", nargs="+", choices=EDITS, default=list(EDITS))
    args = parser.parse_args()
    args.native, args.release = args.native.resolve(), args.release.resolve()
    with tempfile.TemporaryDirectory() as tmp:
        scenes = {scene: screen(Path(tmp), args, scene) for scene in args.scenes}
    gains = [job["vs_released"] for row in scenes.values() for job in row["jobs"].values()]
    print(json.dumps(dict(size=args.size, preset=args.preset, group=args.group, scenes=scenes,
                          geomean=geometric_mean(gains), worst=min(gains), best=max(gains)), indent=1))
