"""Opt-in AV1 encode-only experiment. Never emits an Auto calibration."""
import argparse
import json
from statistics import median
import time
from pathlib import Path
import subprocess
import tempfile

import numpy as np

from hardware_corpus import scenes
from hardware_rd import curves, score, timed_movie
from main10_rd import payload
from run import digest

COLOR = ["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]


def amf_options(bframes, analysis, depth, *, caq=False):
    # AMD AV1 API: QVBR/HQVBR/HQCBR implicitly require 8-bit PA.
    # Keep peak VBR across the ablations and never retry with less precision.
    if depth not in (8, 10) or (depth == 10 and analysis):
        raise ValueError("PreAnalysis requires 8-bit NV12")
    if caq and not analysis:
        raise ValueError("this trial pairs CAQ with explicit PreAnalysis")
    b = "2" if bframes else "0"
    return ["-c:v", "av1_amf", "-usage", "transcoding", "-preset", "quality",
            "-rc", "vbr_peak", "-max_b_frames", b, "-bf", b,
            "-preanalysis", str(int(analysis)), "-aq_mode", "caq" if caq else "none",
            "-pix_fmt", "+nv12" if depth == 8 else "+p010le"] + (
                ["-pa_adaptive_mini_gop", "false", "-pa_lookahead_buffer_depth", "40"] if analysis else [])


def encode(source, movie, fmt, w, h, rate, options):
    cmd = ["ffmpeg", "-nostdin", "-hide_banner", "-v", "warning", "-xerror",
           "-f", "rawvideo", "-pixel_format", fmt, "-video_size", f"{w}x{h}",
           "-framerate", "30", "-i", source, *options, "-g", "120",
           "-b:v", f"{rate}k", "-maxrate", f"{2*rate}k", "-bufsize", f"{2*rate}k",
           *COLOR, movie]
    # A driver can clamp unsupported settings while still returning success.
    result = subprocess.run(cmd, capture_output=True, timeout=600)
    warnings = [line for line in result.stderr.splitlines()
                if b"Estimating duration from bitrate" not in line
                and not line.startswith(b"Svt[info]")
                and line != b"Svt[warn]: Failed to set thread priority"]
    if result.returncode or warnings:
        raise ValueError(f"encoder refused or warned: {result.stderr.decode(errors='replace')}")


W, H, N = 640, 384, 12


def sentinel():
    # Both values collapse to code 128 on ordinary 8-bit rounding/truncation.
    # Reverse the pattern halfway through so a fixed spatial bias cannot pass.
    y = np.full((N, H * 3 // 2, W), 512, dtype="<u2")
    y[:N//2, :H, W//2:] += 1
    y[N//2:, :H, :W//2] += 1
    return y


def verify_depth(info, raw):
    stream, = info["streams"]
    if (stream["codec_name"], stream["pix_fmt"], stream["width"], stream["height"]) != (
            "av1", "yuv420p10le", W, H):
        raise ValueError("expected native 10-bit AV1")
    payload(info, N)
    y = np.frombuffer(raw, "<u2").reshape(N, H * 3 // 2, W)[:, :H]
    left = y[:, :, :W//2].mean(axis=(1, 2))
    right = y[:, :, W//2:].mean(axis=(1, 2))
    delta = right - left
    delta[N//2:] *= -1
    if not np.all((delta >= .5) & (delta <= 1.5)):
        raise ValueError(f"lost one-code contrast: {delta.tolist()}")
    # A spatial mix of 512 and 516 can average 513 after an 8-bit round trip.
    # Require the actual off-grid code on most of each bright patch.
    for i, frame in enumerate(y):
        bright = frame[:, W//2:] if i < N//2 else frame[:, :W//2]
        if np.count_nonzero(bright == 513) <= bright.size // 2:
            raise ValueError(f"lost bright patch precision at frame {i}")
    return delta.tolist()


def probe(root):
    source, movie = root / "probe.p010", root / "probe.mp4"
    (sentinel() << 6).astype("<u2").tofile(source)
    encode(source, movie, "p010le", W, H, 8000, amf_options(False, False, 10))
    info = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v", "-show_entries",
        "stream=codec_name,pix_fmt,width,height,time_base,avg_frame_rate:packet=pts,duration,size,flags",
        "-of", "json", movie], timeout=30))
    raw = subprocess.check_output(["ffmpeg", "-v", "error", "-xerror", "-i", movie,
                                   "-fps_mode", "passthrough", "-pix_fmt", "+yuv420p10le",
                                   "-f", "rawvideo", "-"], timeout=30)
    return verify_depth(info, raw)


def pack_nv12(source, dest, w, h, frames):
    pixels = w * h
    with source.open("rb") as src, dest.open("xb") as out:
        for _ in range(frames):
            out.write(src.read(pixels))
            uv = np.frombuffer(src.read(pixels // 2), np.uint8).reshape(2, pixels // 4)
            out.write(uv.T.tobytes())
        if src.read(1):
            raise ValueError("extra I420 data")


def compare(reducer, base, head):
    rows = [" ".join(map(str, [arm, *point]))
            for arm, points in (("base", base), ("head", head)) for point in points]
    report = subprocess.check_output([reducer.resolve(), "--wall-us"], text=True,
                                     input="\n".join(rows) + "\n", timeout=30)
    return curves(report)["curves"]


def losses(software, b2):
    # The existing hardware screen tolerates +2%. This experiment does not.
    return [name for name, row in software.items()
            if row["bd_pct"] > 0 or row["mean_speed"] < 5 or b2[name]["bd_pct"] >= 0]


def sweep(job, reducer, root, emit):
    w, h = job.size
    nv12 = root / "input.nv12"
    pack_nv12(job.reference, nv12, w, h, job.frames)
    arms = {
        "svt": (job.reference, "yuv420p", ["-c:v", "libsvtav1", "-preset", "8",
                                         "-svtav1-params", "tune=0"]),
        "p": (nv12, "nv12", amf_options(False, False, 8)),
        "b2": (nv12, "nv12", amf_options(True, False, 8)),
        "b2_pa": (nv12, "nv12", amf_options(True, True, 8)),
        "b2_caq": (nv12, "nv12", amf_options(True, True, 8, caq=True)),
    }
    points = {name: [] for name in arms}
    unchanged = {("p", "b2"), ("b2", "b2_pa"), ("b2_pa", "b2_caq")}
    for rate in job.kbps:
        times = {name: [] for name in arms}
        hashes = {}
        # Balance launch order. Score once only if both movies match.
        for name in [*arms, *reversed(arms)]:
            source, fmt, opts = arms[name]
            movie = root / f"{name}.mp4"
            movie.unlink(missing_ok=True)
            start = time.monotonic_ns()
            encode(source, movie, fmt, w, h, rate, opts)
            wall = (time.monotonic_ns() - start) // 1000
            times[name].append(wall)
            sha = digest(movie)
            emit(arm=name, kbps=rate, options=opts, wall_us=wall, movie_sha256=sha)
            if hashes.setdefault(name, sha) != sha:
                raise ValueError(f"unstable {name} movie at {rate} kbps")
        unchanged = {(a, b) for a, b in unchanged if hashes[a] == hashes[b]}
        for name in arms:
            movie = root / f"{name}.mp4"
            with timed_movie(movie, hashes[name]):
                result = score(movie, job, root, None)
            emit(arm=name, kbps=rate, **result)
            points[name].append((rate, result["video_bytes"], round(median(times[name])), *result["quality"]))
    if unchanged:
        raise ValueError(f"indistinguishable arm(s) across ladder: {sorted(unchanged)}")
    software = compare(reducer, points["svt"], points["b2_caq"])
    b2 = compare(reducer, points["b2"], points["b2_caq"])
    failed = losses(software, b2)
    emit(caq_vs_svt=software, caq_vs_b2=b2, failed_metrics=failed,
         caq_vs_pa=compare(reducer, points["b2_pa"], points["b2_caq"]),
         pa_vs_b2=compare(reducer, points["b2"], points["b2_pa"]),
         b2_vs_p=compare(reducer, points["p"], points["b2"]))
    return bool(failed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", type=Path)
    parser.add_argument("reducer", type=Path)
    parser.add_argument("receipt", type=Path)
    args = parser.parse_args()
    plan = json.loads(args.plan.read_text())
    size, frames, rates = plan["size"], plan["frames"], plan["kbps"]
    w, h = size
    names = scenes(size)
    if (plan["api"] != "amf" or plan["codec"] != "av1" or not plan["generation"]
            or set(plan["scenes"]) != set(names) or len(rates) < 4 or rates != sorted(set(rates))
            or any(type(x) is not int or x <= 0 for x in (w, h, frames, *rates))
            or w % 2 or h % 2 or frames < 120 or min(rates) < 50 or max(rates) > 100000):
        parser.error(f"need amf av1, even dimensions, >=120 frames, increasing rates and {names}")
    failed = []
    with args.receipt.open("x") as out:
        def emit(**row):
            print(json.dumps(row, allow_nan=False), file=out, flush=True)

        emit(regime="HW cold process, encode only", automatic=False, generation=plan["generation"],
             size=size, frames=frames, kbps=rates, reducer_sha256=digest(args.reducer),
             ffmpeg=subprocess.check_output(["ffmpeg", "-version"], text=True, timeout=10).splitlines()[0])
        with tempfile.TemporaryDirectory() as td:
            emit(p010_delta=probe(Path(td)))
        for name in names:
            source = args.plan.parent / plan["scenes"][name]["reference"]
            before = digest(source)
            emit(scene=name, reference_sha256=before)
            job = argparse.Namespace(reference=source, size=size, frames=frames, codec="av1", kbps=rates)
            with tempfile.TemporaryDirectory() as td:
                if sweep(job, args.reducer, Path(td), emit):
                    failed.append(name)
            if digest(source) != before:
                raise ValueError("reference changed during sweep")
        emit(complete=True, failed_scenes=failed, automatic=False)
    return int(bool(failed))


if __name__ == "__main__":
    raise SystemExit(main())
