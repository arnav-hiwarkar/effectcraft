"""Linux lab caller for the soft-composition renderer and operator-installed SVT.

Only verified, video-only MP4 trials are linked into a fresh directory. A
successful sweep is evidence for review, never a production quality pass.
"""

import argparse
from fractions import Fraction
import hashlib
import json
import math
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import time


def require(ok, why):
    if not ok:
        raise ValueError(why)


def digest(file):
    result = hashlib.sha256()
    for block in iter(lambda: file.read(1024 * 1024), b""):
        result.update(block)
    return result.hexdigest()


def file_hash(path):
    with path.open("rb") as f:
        return digest(f)


def renderer(args, action, d):
    return [args.renderer, action, args.project, str(args.comp), str(d)]


def pipe(args, d, consumer, cwd, **options):
    """Both children share one wall limit, including blocked stdin writes."""
    end = time.monotonic() + args.timeout
    producer = subprocess.Popen(renderer(args, "frames", d), stdout=subprocess.PIPE, cwd=cwd)
    child = None
    try:
        child = subprocess.Popen(consumer, stdin=producer.stdout, cwd=cwd, **options)
        producer.stdout.close()
        for proc in (child, producer):
            if proc.wait(timeout=max(0, end - time.monotonic())) != 0:
                raise RuntimeError("render or consumer failed, rejecting the entire trial")
    finally:
        producer.stdout.close()
        for proc in (producer, child):
            if proc is not None:
                proc.kill()
                proc.wait()


def svt_args(exe, p, kbps):
    d = p["denom"]
    return [exe, "-i", "stdin", "-b", "video.ivf", "--progress", "0",
            "-w", str(p["width"]), "-h", str(p["height"]), "-n", str(p["frames"]),
            "--fps-num", str(p["num"]), "--fps-denom", str(p["den"]), "--input-depth", "8",
            "--preset", "8", "--lp", "2", "--pred-struct", "2", "--passes", "1",
            "--rc", "1", "--tbr", str(kbps), "--irefresh-type", "2",
            "--color-primaries", "1", "--transfer-characteristics", "1",
            "--matrix-coefficients", "1", "--color-range", "0",
            "--superres-mode", "0" if d == 8 else "1",
            "--superres-denom", str(d), "--superres-kf-denom", str(d)]


def svt_config(log, kbps, expected_sdk=None):
    # An executable pin alone does not identify the dynamically linked SDK.
    version = re.findall(r"SVT-AV1 Encoder Lib\s+(\S+)", log)
    presets = re.findall(r"preset / tune / pred struct\s*:\s*(\d+) / ([^/\n]+) / ([^\n]+)", log)
    rates = re.findall(r"BRC mode / target bitrate \(kbps\)\s*:\s*(\w+) / (\d+)", log)
    require(len(version) == len(presets) == 1, "missing or ambiguous SVT configuration")
    if expected_sdk is not None:
        require(version[0] == expected_sdk, f"expected SVT SDK {expected_sdk}, observed {version[0]}")
    preset, tune, structure = presets[0]
    require(preset == "8" and structure.strip() == "random access", "unexpected SVT preset or prediction structure")
    require(rates == [("VBR", str(kbps))], "SVT did not report the requested VBR target")
    return dict(sdk=version[0], preset=int(preset), tune=tune.strip(), prediction=structure.strip())


def verify_trace(lines, d, frames):
    # Only non-show-existing frames carry superres_params. Verify all coded
    # pictures, including hidden references. No reliance on the encoder argv.
    fields = re.compile(r"\b(enable_superres|use_superres|coded_denom|show_existing_frame|show_frame)\s+.*?=\s*(\d+)\s*$")
    enabled = coded = displayed = 0
    pending = set()
    for line in lines:
        match = fields.search(line)
        if not match:
            continue
        name, value = match[1], int(match[2])
        if name == "enable_superres":
            require(not pending and value == int(d != 8), "unexpected sequence configuration")
            enabled += 1
        elif name == "show_existing_frame":
            require(enabled and not pending and value in (0, 1), "incomplete AV1 picture evidence")
            coded += value == 0
            displayed += value
            if not value:
                pending.add("show_frame")
                if d != 8:
                    pending.update(("use_superres", "coded_denom"))
        else:
            require(name in pending, f"unexpected or repeated {name}")
            pending.remove(name)
            if name == "show_frame":
                require(value in (0, 1), "invalid show_frame")
                displayed += value
            elif name == "coded_denom":
                require(value + 9 == d, "wrong coded denominator")
            else:
                require(value == 1, "fixed super-resolution was disabled")
    require(coded and not pending and displayed == frames, "missing AV1 header evidence")
    return coded


def verify_movie(args, p, cwd):
    movie = "delivery.mp4"
    with (cwd / "trace").open("w+") as log:
        subprocess.run([args.ffmpeg, "-nostdin", "-v", "info", "-i", movie, "-map", "0:v:0",
                        "-c:v", "copy", "-bsf:v", "trace_headers", "-f", "null", "-"],
                       cwd=cwd, stderr=log, check=True, timeout=args.timeout)
        log.seek(0)
        coded = verify_trace(log, p["denom"], p["frames"])
    info = json.loads(subprocess.check_output([
        args.ffprobe, "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=codec_name,width,height,pix_fmt,time_base,color_range,color_space,color_transfer,color_primaries:"
        "frame=pts,width,height,key_frame", "-of", "json", movie], cwd=cwd, timeout=args.timeout))
    stream, = info["streams"]
    size = p["width"], p["height"]
    require(stream["codec_name"] == "av1" and stream["pix_fmt"] == "yuv420p"
            and (stream["width"], stream["height"]) == size, "wrong AV1 output geometry or format")
    require(stream["color_range"] == "tv" and all(stream[k] == "bt709" for k in
            ("color_space", "color_transfer", "color_primaries")), "wrong colour or range")
    frames = info["frames"]
    packets = json.loads(subprocess.check_output([
        args.ffprobe, "-v", "error", "-select_streams", "v:0", "-show_entries",
        "packet=size", "-of", "json", movie], cwd=cwd, timeout=args.timeout))
    payload = sum(int(e["size"]) for e in packets["packets"])
    require(payload > 0 and len(frames) == p["frames"] and frames[0]["key_frame"], "incomplete decode")
    clock = Fraction(stream["time_base"])
    for i, f in enumerate(frames):
        require((f["width"], f["height"]) == size, "display dimensions changed")
        require(int(f["pts"]) * clock == Fraction(i * p["den"], p["num"]), "off-grid decoded frame")
    subprocess.run([args.ffmpeg, "-nostdin", "-v", "error", "-xerror", "-c:v", "libdav1d",
                    "-i", movie, "-map", "0:v:0", "-f", "null", "-"], cwd=cwd, check=True, timeout=args.timeout)
    return coded, payload


def quality(args, p, cwd):
    if not args.model:
        return None
    # Run a separate full-resolution reference render. Metric time is never
    # charged as encode time. Fixed local names avoid filter-string escaping.
    os.symlink(args.model, cwd / "model.json")
    graph = ("[0:v]settb=AVTB,setpts=PTS-STARTPTS[dist];[1:v]settb=AVTB,setpts=PTS-STARTPTS[ref];"
             "[dist][ref]libvmaf=model=path=model.json:log_fmt=json:log_path=score.json:shortest=1")
    pipe(args, 8, [args.ffmpeg, "-v", "error", "-xerror", "-c:v", "libdav1d", "-i", "delivery.mp4",
                   "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f'{p["width"]}x{p["height"]}',
                   "-framerate", f'{p["num"]}/{p["den"]}', "-i", "pipe:0", "-lavfi", graph, "-f", "null", "-"], cwd)
    rows = json.loads((cwd / "score.json").read_text())["frames"]
    scores = [float(row["metrics"]["vmaf"]) for row in rows]
    require(len(scores) == p["frames"] and all(map(math.isfinite, scores)), "missing VMAF frames")
    return sum(scores) / len(scores)


def trial(args, sdk, d, cwd):
    plan = json.loads(subprocess.check_output(renderer(args, "plan", d), timeout=args.timeout))
    require(plan["denom"] == d and plan["class"] == "blurred-solids", "ineligible render")
    for axis in ("width", "height"):
        require(plan["render_" + axis] == (8 * plan[axis] + d // 2) // d, "unexpected render grid")
    start = time.monotonic_ns()
    with (cwd / "svt.log").open("wb") as log:
        fd = sdk.fileno()
        pipe(args, d, svt_args(f"/proc/self/fd/{fd}", plan, args.kbps), cwd,
             pass_fds=(fd,), env={}, stdout=log, stderr=log)
    subprocess.run([args.ffmpeg, "-nostdin", "-v", "error", "-xerror", "-f", "ivf", "-i", "video.ivf",
                    "-map", "0:v:0", "-c:v", "copy", "delivery.mp4"], cwd=cwd, timeout=args.timeout, check=True)
    mux_ns = time.monotonic_ns() - start
    config = svt_config((cwd / "svt.log").read_text(errors="replace"), args.kbps, args.sdk_version)
    coded, payload = verify_movie(args, plan, cwd)
    score = quality(args, plan, cwd)
    return dict(plan, config=config, render_encode_mux_ns=mux_ns, video_bytes=payload, coded_frames=coded, vmaf=score)


def compare(baseline, row):
    row["speed"] = baseline["render_encode_mux_ns"] / row["render_encode_mux_ns"]
    row["payload_ratio"] = row["video_bytes"] / baseline["video_bytes"]
    matched = abs(row["video_bytes"] - baseline["video_bytes"]) * 20 <= baseline["video_bytes"]
    row["status"] = "hold"
    if baseline["vmaf"] is not None and row["vmaf"] is not None:
        row["vmaf_loss"] = baseline["vmaf"] - row["vmaf"]
        if matched and row["vmaf_loss"] <= 2 and row["speed"] > 1:
            row["status"] = "review"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("renderer", "encoder", "ffmpeg", "ffprobe", "project", "output"):
        parser.add_argument("--" + flag, required=True, type=Path)
    parser.add_argument("--sha256", required=True, help="operator's SVT executable pin")
    parser.add_argument("--sdk-version", help="require exact SDK token in SVT log (e.g. v4.0.0)") 
    parser.add_argument("--comp", required=True, type=int)
    parser.add_argument("--kbps", required=True, type=int)
    parser.add_argument("--regime", default="soft", choices=(
        "soft", "glow", "demo", "title", "cards", "moving", "footage", "heavy", "4K", "alpha", "10-bit", "odd"))
    parser.add_argument("--denom", type=int, choices=range(10, 17), help="one candidate only, always paired with full")
    parser.add_argument("--model", type=Path, help="operator's libvmaf model JSON")
    parser.add_argument("--timeout", type=int, default=600)
    args = parser.parse_args()
    require(50 <= args.kbps <= 100000 and 1 <= args.timeout <= 86400, "invalid bitrate or timeout")
    for path in (args.encoder, args.renderer, args.ffmpeg, args.ffprobe, args.project, args.output, args.model):
        require(path is None or path.is_absolute(), "use absolute paths")
    require(args.encoder.name == "SvtAv1EncApp" and not args.encoder.is_symlink(), "expected a native SVT CLI installation")
    with args.encoder.open("rb") as sdk:
        meta = os.fstat(sdk.fileno())
        require(stat.S_ISREG(meta.st_mode) and not meta.st_mode & 0o6022 and sdk.read(4) == b"\x7fELF", "unsafe executable mode or format")
        sdk.seek(0)
        require(digest(sdk) == args.sha256.lower(), "SVT program pin mismatch")
        sdk.seek(0)
        source = file_hash(args.project)
        model = file_hash(args.model) if args.model else None
        args.output.mkdir(mode=0o700)
        identity = dict(project=source, encoder=args.sha256, model=model, kbps=args.kbps, comp=args.comp, regime=args.regime)
        if args.sdk_version is not None:
            identity["expected_sdk"] = args.sdk_version
        for d in [8, *([args.denom] if args.denom else range(10, 17))]:
            with tempfile.TemporaryDirectory(dir=args.output) as work:
                cwd = Path(work)
                try:
                    row = trial(args, sdk, d, cwd)
                    require(file_hash(args.project) == source, "source changed during sweep")
                    require(not args.model or file_hash(args.model) == model, "VMAF model changed")
                    if d != 8:
                        for key in ("config", "width", "height", "num", "den", "frames", "format"):
                            require(row[key] == baseline[key], f"candidate changed {key}")
                except (OSError, ValueError, RuntimeError, subprocess.SubprocessError, KeyError) as exc:
                    failed = dict(identity, denom=d, status="rejected", error=str(exc))
                    with (args.output / "measurements.jsonl").open("a") as report:
                        print(json.dumps(failed), file=report)
                    if (cwd / "svt.log").is_file():
                        os.link(cwd / "svt.log", args.output / f"d{d}.log")
                    raise
                row.update(identity)
                if d == 8:
                    baseline = row
                    row["status"] = "control"
                else:
                    compare(baseline, row)
                # No trial can replace a prior output. A failed child or check
                # leaves its candidate private in the temporary directory.
                os.link(cwd / "delivery.mp4", args.output / f"d{d}.mp4")
                os.link(cwd / "svt.log", args.output / f"d{d}.log")
                with (args.output / "measurements.jsonl").open("a") as report:
                    print(json.dumps(row, allow_nan=False), file=report)
                print(json.dumps(row, allow_nan=False), flush=True)


if __name__ == "__main__":
    main()
