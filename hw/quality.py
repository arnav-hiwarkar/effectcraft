"""Decode every picture and compare the exact 8-bit planar reference in presentation order."""
from fractions import Fraction
import gzip
import hashlib
import json
import math
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
from corpus import CODECS, SCENES, spec

root = Path(sys.argv[1]).resolve()

def run(args):
    proc = subprocess.run(args, capture_output=True, text=True, timeout=180)
    warnings = [line for line in proc.stderr.splitlines() if "Estimating duration from bitrate" not in line]
    if proc.returncode or warnings:
        raise RuntimeError(f"{args}: {proc.returncode} {proc.stderr[-2500:]}")
    return proc.stdout

def inspect(path, codec, spec, depth=8):
    width, height, rate, count = spec
    data = json.loads(run(["ffprobe", "-v", "warning", "-select_streams", "v",
                           "-show_streams", "-show_frames", "-show_entries",
                           "stream=codec_name,profile,level,width,height,pix_fmt,color_space,color_range,color_primaries,color_transfer,chroma_location,avg_frame_rate,time_base,start_pts,duration_ts,bit_rate:frame=pts,key_frame",
                           "-of", "json", path]))
    stream, = data["streams"]
    print(path.name, path.stat().st_size, stream)
    expected = dict(codec_name=codec, width=width, height=height, start_pts=0,
                    pix_fmt="yuv420p" if depth == 8 else "yuv420p10le",
                    profile="Main 10" if depth == 10 else ("High" if codec == "h264" else "Main"),
                    color_space="bt709", color_range="tv", color_transfer="bt709", color_primaries="bt709")
    for key, value in expected.items():
        if stream.get(key) != value:
            raise RuntimeError(f"{path.name} {key} expected {value}, got {stream.get(key)}")
    tb = Fraction(stream["time_base"])
    if Fraction(stream["avg_frame_rate"]) != rate or stream["duration_ts"] * tb != count / rate:
        raise RuntimeError(f"{path.name} wrong duration or fps")
    frames = data["frames"]
    if len(frames) != count or not frames[0]["key_frame"]:
        raise RuntimeError(f"{path.name} expected {count} pictures starting with a keyframe")
    if any(frame["pts"] * tb != n / rate for n, frame in enumerate(frames)):
        raise RuntimeError(f"{path.name} presentation timeline differs from the source")
    keys = [n for n, frame in enumerate(frames) if frame["key_frame"]]
    if max(b - a for a, b in zip(keys, keys[1:] + [count])) > min(count // 3, 30):
        raise RuntimeError(f"{path.name} missing the periodic sync sample")
    if len(keys) > 1:
        seek_check(path, keys[len(keys) // 2], rate, count)
    return stream

def seek_check(path, index, rate, count):
    # Seek to a declared sync point and compare the following decoded pictures
    # against linear decoding. The timestamp is rounded up to a microsecond.
    when = math.ceil(index * 1_000_000 / rate)
    def hashes(args):
        data = run(["ffmpeg", "-nostdin", "-v", "warning", "-xerror", "-err_detect", "explode",
                    *args, "-i", path, "-map", "0:v", "-fps_mode", "passthrough", "-f", "framehash", "-"])
        return [line.split(",")[-1].strip() for line in data.splitlines() if not line.startswith("#")]
    linear = hashes([])
    seek = hashes(["-ss", f"{when}us", "-noaccurate_seek"])
    if len(linear) != count or seek != linear[index:]:
        raise RuntimeError(f"{path.name} keyframe {index} is not independently seekable")
    print(path.name, "seeked from frame", index, "matches linear decode")

def check_audio(scene, path):
    data = json.loads(run(["ffprobe", "-v", "warning", "-select_streams", "a",
                           "-show_streams", "-show_frames", "-show_entries",
                           "stream=codec_name,channels,start_pts,duration_ts,time_base,sample_rate:frame=pts,nb_samples",
                           "-of", "json", path]))
    if scene != "footage":
        if data.get("streams"):
            raise RuntimeError(f"{path.name}: unexpected audio")
        return None
    stream, = data["streams"]
    tb = Fraction(stream["time_base"])
    if (stream["codec_name"] != "aac" or stream["channels"] != 2
            or int(stream["sample_rate"]) != 48000 or stream["start_pts"] != 0
            or stream["duration_ts"] * tb != 2):
        raise RuntimeError(f"{path.name}: audio track changed")
    n = 0
    for frame in data["frames"]:
        if frame["pts"] * tb != Fraction(n, 48000):
            raise RuntimeError(f"{path.name}: audio timeline changed")
        n += frame["nb_samples"]
    if not 96000 <= n < 97024:
        raise RuntimeError(f"{path.name}: unexpected AAC padding")
    return run(["ffmpeg", "-nostdin", "-v", "warning", "-xerror", "-err_detect", "explode",
                "-i", path, "-map", "0:a", "-f", "hash", "-"])

def quality(scene, codec, mode, raw, directory):
    movie = root / f"{scene}-{mode}-{codec}.mp4"
    width, height, fps, frames = spec(scene)
    metadata = inspect(movie, codec, spec(scene))
    stats = directory / f"{movie.stem}.txt"
    run(["ffmpeg", "-nostdin", "-v", "warning", "-xerror", "-err_detect", "explode",
         "-i", movie, "-f", "rawvideo", "-pix_fmt", "yuv420p", "-video_size", f"{width}x{height}",
         "-framerate", str(fps), "-i", raw, "-filter_complex",
         f"[0:v]settb=AVTB[a];[1:v]settb=AVTB[b];[a][b]psnr=stats_file={stats}:shortest=1[out]",
         "-map", "[out]", "-f", "null", "-"])
    data = [dict(x.split(":") for x in line.split()) for line in stats.read_text().splitlines()]
    if len(data) != frames:
        raise RuntimeError(f"{movie} compared {len(data)} of {frames} frames")
    return metadata.get("chroma_location"), movie.stat().st_size, data, check_audio(scene, movie)

def compare(scene):
    with tempfile.TemporaryDirectory() as td:
        directory = Path(td)
        raw = directory / "input.yuv"
        width, height, _, frames = spec(scene)
        expected = width * height * 3 // 2 * frames
        digest = hashlib.sha256()
        with gzip.open(root / f"{scene}.yuv.gz", "rb") as source, raw.open("xb") as dest:
            for chunk in iter(lambda: source.read(1 << 20), b""):
                if dest.tell() + len(chunk) > expected:
                    raise ValueError(f"{scene}: too many source bytes")
                digest.update(chunk)
                dest.write(chunk)
        if raw.stat().st_size != expected or digest.hexdigest() != (root / f"{scene}.sha256").read_text():
            raise ValueError(f"{scene}: capture count or digest mismatch")
        for codec in CODECS:
            loc_a, size_a, before, audio_a = quality(scene, codec, "builtin", raw, directory)
            loc_b, size_b, after, audio_b = quality(scene, codec, "vt", raw, directory)
            if audio_a != audio_b:
                raise ValueError(f"{scene}: decoded audio changed")
            if not loc_a or loc_a != loc_b:
                raise ValueError(f"{scene}: chroma siting unknown or changed: {loc_a}, {loc_b}")
            print(scene, codec, "VT size / software", size_b / size_a)
            for metric in ["psnr_y", "psnr_u", "psnr_v", "psnr_avg"]:
                a, b = [[float(frame[metric]) for frame in series] for series in (before, after)]
                delta = [0 if x == y else y - x for x, y in zip(a, b)]
                print(scene, codec, metric, "mean dB", statistics.mean(a), statistics.mean(b),
                      "worst paired delta dB", min(delta), "at frame", delta.index(min(delta)))

failures = []
for scene in SCENES:
    try:
        compare(scene)
    except Exception as exc:
        failures.append(f"{scene}: {exc}")
        print("ERROR", failures[-1])
for filename, codec, depth in [("odd-h264.mp4", "h264", 8), ("odd-hevc.mp4", "hevc", 8), ("main10.mp4", "hevc", 10)]:
    shape = (1920, 1080, Fraction(30), 30) if depth == 10 else (1918, 1078, Fraction(30), 60)
    inspect(root / filename, codec, shape, depth)
    run(["ffmpeg", "-nostdin", "-v", "warning", "-xerror", "-err_detect", "explode",
         "-i", root / filename, "-map", "0:v", "-f", "null", "-"])
if failures:
    sys.exit(f"{len(failures)} scene(s) failed independent checks")
print("Single-rate screen only. No BD-rate, conformance, hardware reconstruction or release claim.")
