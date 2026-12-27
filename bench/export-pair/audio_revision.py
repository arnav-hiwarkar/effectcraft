"""H67: whole-track reuse in a private, fixed-settings cuts-only MP4 job."""
import json
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time

from hevc_revision import child
from run import digest


def ffmpeg(root, *args):
    return child(["ffmpeg", "-nostdin", "-v", "error", "-xerror", *args], root)


def deliver(root, name, seed=None):
    # Only files made inside this run. Rate, layout, start, encoder and
    # settings are fixed. A PCM digest alone cannot key arbitrary projects.
    start = time.monotonic_ns()
    pcm, prior = root / "mix.wav", root / "prior.mp4"
    route = "fresh"
    if seed:
        if digest(pcm) != seed[0]:
            route = "changed-mix"
        elif not prior.is_file() or digest(prior) != seed[1]:
            route = "invalid-prior"
        else:
            route = "whole-track"
    reuse = route == "whole-track"
    movie = root / name
    peak = ffmpeg(root, "-f", "concat", "-i", "cuts.txt", "-i", prior if reuse else pcm,
                  "-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy",
                  "-c:a", "copy" if reuse else "aac", "-b:a", "160k", movie)
    return dict(route=route, ns=time.monotonic_ns() - start, peak_child_kib=peak,
                bytes=movie.stat().st_size, sha256=digest(movie))


def verify(movie, seconds):
    streams = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-show_entries",
        "stream=codec_name,start_pts,duration_ts,time_base,nb_frames,sample_rate,channels",
        "-of", "json", movie]))["streams"]
    video, audio = streams
    if (video["codec_name"] != "h264" or int(video["nb_frames"]) != seconds * 30
            or audio["codec_name"] != "aac" or audio["channels"] != 2
            or audio["sample_rate"] != "48000" or audio["time_base"] != "1/48000"
            or audio["duration_ts"] != seconds * 48000 or audio["start_pts"] or video["start_pts"]):
        raise ValueError(f"bad delivery clock or format: {streams}")
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-i", movie,
                    "-map", "0", "-f", "null", "-"], check=True)


def screen(root, seconds):
    # Original procedural picture sources and a continuous stereo test signal.
    for clip, source in enumerate(("testsrc2", "smptebars")):
        ffmpeg(root, "-f", "lavfi", "-i", f"{source}=size=640x360:rate=30",
               "-frames:v", str(seconds * 15), "-c:v", "libx264", "-threads", "2",
               "-bf", "0", f"{clip}.mp4")
    ffmpeg(root, "-f", "lavfi", "-i",
           f"aevalsrc=0.2*sin(2200*t)|0.3*cos(3300*t):s=48000:d={seconds}", "mix.wav")
    cuts = root / "cuts.txt"
    cuts.write_text("file 0.mp4\nfile 1.mp4\n")
    prior = deliver(root, "prior.mp4")
    seed = digest(root / "mix.wav"), prior["sha256"]
    cuts.write_text("file 1.mp4\nfile 0.mp4\n")
    ratios = []
    for i in range(5):
        rows = {}
        for arm in (("fresh", "reuse") if i % 2 == 0 else ("reuse", "fresh")):
            rows[arm] = deliver(root, f"{arm}{i}.mp4", seed if arm == "reuse" else None)
        fresh, reuse = rows["fresh"], rows["reuse"]
        if (reuse["route"] != "whole-track" or reuse["sha256"] != fresh["sha256"]
                or fresh["sha256"] == seed[1]):
            raise ValueError(f"missing hit, stale revision or different movie: {rows}")
        if i == 0:
            verify(root / "fresh0.mp4", seconds)
        ratios.append(fresh["ns"] / reuse["ns"])
        print(json.dumps(dict(seconds=seconds, pair=i, **rows)), flush=True)
    print(json.dumps(dict(seconds=seconds, paired_speedup=median(ratios),
                          saved_share=1 - 1 / median(ratios), prior=prior)), flush=True)


if __name__ == "__main__":
    for length in (1, 30):
        with tempfile.TemporaryDirectory() as tmp:
            screen(Path(tmp), length)
