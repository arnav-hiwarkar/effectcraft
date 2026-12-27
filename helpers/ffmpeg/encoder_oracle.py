"""Offline I420 encoder screen. Supply trusted tools. Never enables a provider."""
import argparse
from fractions import Fraction
import hashlib
import json
import math
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time


# Direct operator-installed programs via the same cold, cut-anchored linker
# as the MP4 experiment. Never pool them with FFmpeg library wrappers.
PIPES = {
    "pipe-svt10": ("av1", "svt-av1"),
    "pipe-libaom": ("av1", "aom-av1-good6"),
    "pipe-kvazaar": ("hevc", "kvazaar"),
}
SVT_TUNES = {
    f"library-svt{preset}-{family}": (preset, family, 5 if family == "vmaf" else 0)
    for preset in (8, 10) for family in ("main", "vmaf", "hdr", "psyex")
}
RECIPES = {
    **{name: ("av1", f"libsvtav1 -preset {preset} -svtav1-params lp=1:tune={tune}")
       for name, (preset, _, tune) in SVT_TUNES.items()},
    **PIPES,
    "x264": ("h264", "libx264 -preset veryfast"),
    "library-x265": ("hevc", "libx265 -preset ultrafast -x265-params pools=1:frame-threads=1:open-gop=0:info=0"),
    "kvazaar": ("hevc", "libkvazaar -kvazaar-params preset=fast,gop=0,owf=0,threads=2"),
    "libaom": ("av1", "libaom-av1 -usage good -cpu-used 6 -row-mt 1"),
    "libvpx": ("vp9", "libvpx-vp9 -deadline good -cpu-used 5 -row-mt 1"),
    "rav1e": ("av1", "librav1e -speed 10"),
    "openh264": ("h264", "libopenh264"),
    **{f"library-svt{p}": ("av1", f"libsvtav1 -preset {p} -svtav1-params lp=1:tune=0") for p in (8, 10, 12)},
}
COLOUR = "-color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709".split()


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def run(command):
    proc = subprocess.run(command, capture_output=True, timeout=600, env={"LC_ALL": "C"})
    log = proc.stderr.decode(errors="replace")
    require(proc.returncode == 0, log[-512:] or f"exit {proc.returncode}")
    return proc.stdout, log


def raw(opts, src):
    return ["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f"{opts.width}x{opts.height}",
            "-framerate", str(opts.fps), *COLOUR, "-i", src]


def policy(recipe):
    if recipe in PIPES:
        return "low-delay", "target-bitrate" if recipe == "pipe-kvazaar" else "cbr"
    if recipe.startswith("library-svt"):
        return "random-access", "ffmpeg-bitrate"
    return "gop-zero" if recipe == "kvazaar" else "library-default", "ffmpeg-bitrate"


def cut_plan(cuts, frames, fps):
    start = 0
    require(len(cuts) < 1024, "too many shots")
    for end in [*cuts, frames]:
        require((2 if end != frames else 1) <= end - start <= 2 * fps, "invalid or overlong shot")
        start = end
    return ",".join(map(str, cuts)) or "-"


def command(opts, route, src, dst, rate):
    codec, settings = RECIPES[opts.recipe]
    if route != "candidate":
        return [getattr(opts, route), codec, src, str(opts.width), str(opts.height), str(opts.fps),
                str(opts.frames), dst, f"k{rate}"]
    if opts.recipe in PIPES:
        return [opts.driver, f"{settings}@sha256:{opts.helper_sha256}", opts.helper, src, dst,
                str(opts.width), str(opts.height), str(opts.fps), "1", str(opts.frames),
                str(rate), str(2 * opts.fps), cut_plan(opts.cuts, opts.frames, opts.fps)]
    return [opts.ffmpeg, "-nostdin", "-hide_banner", "-xerror", *raw(opts, src), "-map", "0:v:0",
            "-fps_mode", "passthrough", "-c:v", *settings.split(), "-threads", "2",
            "-b:v", f"{rate}k", "-g", str(opts.fps * 2), *COLOUR, dst]


def validate(opts, stdout, log, rate, route):
    codec, settings = RECIPES[opts.recipe]
    if route != "candidate":
        receipt = f"craft-{codec} k{rate} {opts.width}x{opts.height} b8 frames={opts.frames} "
        require(stdout.startswith(receipt.encode()), "wrong Craft route, input or rate")
        return
    if opts.recipe in PIPES:
        receipt = (f"{settings}@sha256:{opts.helper_sha256} k{rate} {opts.width}x{opts.height} "
                   f"b8 frames={opts.frames} reused=0")
        prediction, mode = policy(opts.recipe)
        cuts = cut_plan(opts.cuts, opts.frames, opts.fps)
        require(log.strip() == f"prediction={prediction} rate_mode={mode} cuts={cuts}", "helper policy mismatch")
        require(stdout.strip() == receipt.encode(), "wrong helper pin, rate, input or cached shot")
        return
    require(f"({settings.split()[0]})" in log, "wrong FFmpeg mapping")
    require(not re.search(r"Error parsing|Unknown option|has not been used|Failed to set (?!thread priority)", log, re.I),
            "rejected or unused encoder option")
    if opts.recipe.startswith("library-svt"):
        preset = opts.recipe.removeprefix("library-svt")
        tunes = ("vq", "visual quality", "0")
        version = None
        if opts.recipe in SVT_TUNES:
            number, family, tune = SVT_TUNES[opts.recipe]
            preset = str(number)
            banners = re.findall(r"SVT \[version\]:[ \t]*([^\r\n]+)", log)
            require(len(banners) == 1, "missing or ambiguous SVT build")
            version = banners[0].strip()
            suffix = {"hdr": "-HDR", "psyex": "-PSYEX"}.get(family, "")
            build = re.match(rf"SVT-AV1{suffix} Encoder Lib v(\d+)\.(\d+)\.(\d+)\b", version, re.I)
            require(build, f"unexpected SVT family: {version}")
            if tune == 5:
                require(tuple(map(int, build.groups())) >= (4, 2, 0), "VMAF needs mainline SVT 4.2+")
                tunes = ("vmaf",)  # Numeric 5 can mean grain in a fork.
        config = re.findall(r"preset / tune / pred struct\s*:\s*(\d+) / ([^/\n]+) / random access", log)
        require(len(config) == 1 and config[0][0] == preset and
                config[0][1].strip().lower() in tunes, f"SVT override {config}")
        return version


def verify(opts, info, codec, cuts=None):
    stream, = info["streams"]
    frames = info["frames"]
    require((stream["codec_name"], stream["width"], stream["height"], stream["pix_fmt"]) ==
            (codec, opts.width, opts.height, "yuv420p"), "changed codec, shape or depth")
    require(len(frames) == opts.frames, "short or long decode")
    step = Fraction(stream["time_base"]) * opts.fps
    last = None
    keys = []
    for i, frame in enumerate(frames):
        require(frame["pts"] * step == i and frame["duration"] * step == 1, "wrong presentation grid")
        if frame["key_frame"]:
            require(last is None or i - last <= 2 * opts.fps, "late key")
            keys.append(i)
            last = i
        require(last is not None and i - last < 2 * opts.fps, "missing key")
    if cuts is not None:
        require(keys == [0, *cuts], "decoded key map differs from editorial cuts")
    return {k: stream.get(k) for k in ("color_range", "color_space", "color_transfer", "color_primaries")}


def measure(opts, src, dst, route):
    fields = ("stream=codec_name,width,height,pix_fmt,time_base,color_range,color_space,color_transfer,color_primaries"
              ":frame=key_frame,pts,duration:packet=size")
    data, _ = run([opts.ffprobe, "-v", "error", "-select_streams", "v:0", "-show_entries", fields,
                   "-of", "json", dst])
    info = json.loads(data)
    items = info["packets_and_frames"]
    packets = [int(p["size"]) for p in items if p["type"] == "packet"]
    info["frames"] = [p for p in items if p["type"] == "frame"]
    colour = verify(opts, info, RECIPES[opts.recipe][0], opts.cuts if route == "candidate" and opts.recipe in PIPES else None)
    require(packets and min(packets) > 0, "missing video packets")
    _, log = run([opts.ffmpeg, "-nostdin", "-xerror", "-hide_banner", "-i", dst, *raw(opts, src),
                  "-filter_complex", "[0:v][1:v]psnr=shortest=1", "-f", "null", "-"])
    match, = re.findall(r"PSNR y:(\S+) u:(\S+) v:(\S+)", log)
    scores = list(map(float, match))
    require(all(math.isfinite(x) and x > 0 for x in scores), "lossless or invalid plane")
    return dict(video_bytes=sum(packets), y=scores[0], u=scores[1], v=scores[2], colour=colour)


def sweep(opts, work, report):
    src = work / "source.yuv"
    shutil.copyfile(opts.source, src)
    require(src.stat().st_size == opts.width * opts.height * opts.frames * 3 // 2, "wrong I420 length")
    report["source"] = digest(src)
    routes = ["candidate"] if opts.smoke else ["stock", "patched", "candidate"]
    tools = {k: getattr(opts, k) for k in ("ffmpeg", "ffprobe", *routes) if k != "candidate"}
    if opts.recipe in PIPES:
        tools.update(driver=opts.driver, helper=opts.helper)
    report["pins"] = {k: digest(path) for k, path in tools.items()}
    if opts.recipe in PIPES:
        require(report["pins"]["helper"] == opts.helper_sha256, "operator helper pin mismatch")
    if not opts.smoke:
        require(report["pins"]["stock"] != report["pins"]["patched"], "duplicate Craft binary")
    codec = RECIPES[opts.recipe][0]
    for route in routes:
        report[route] = []
    for rate in opts.rates:
        for route in routes:
            prediction, mode = policy(opts.recipe) if route == "candidate" else ("craft-default", "target-bitrate")
            report[route].append(dict(prediction=prediction, rate_mode=mode, source=report["source"], backend=opts.recipe if route == "candidate" else route,
                                      kbps=rate, wall_ns=[], verified=False))
        if opts.recipe in PIPES:
            report["candidate"][-1].update(cuts=opts.cuts, helper=report["pins"]["helper"],
                                           driver=report["pins"]["driver"], reused=0)
        for iteration in range(1 if opts.smoke else 5):
            order = routes[iteration % len(routes):] + routes[:iteration % len(routes)]
            for route in order:
                point = report[route][-1]
                dst = work / ("out.ivf" if codec == "vp9" else "out.mp4")
                cmd = command(opts, route, src, dst, rate)
                start = time.monotonic_ns()
                out, log = run(cmd)
                point["wall_ns"].append(time.monotonic_ns() - start)
                version = validate(opts, out, log, rate, route)
                if version:
                    require(report.setdefault("svt_build", version) == version, "SVT build changed")
                point.setdefault("thread_priority_warnings", []).append(log.count("Failed to set thread priority"))
                fingerprint = digest(dst)
                if iteration == 0:
                    point.update(measure(opts, src, dst, route), file_sha256=fingerprint)
                else:
                    require(point["file_sha256"] == fingerprint, "unstable bitstream")
                dst.unlink()
                point["verified"] = iteration == 4
    require(report["source"] == digest(src) and report["pins"] == {k: digest(v) for k, v in tools.items()},
            "inputs changed during sweep")
    report["status"] = "smoke" if opts.smoke else "measured"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for tool in ("ffmpeg", "ffprobe", "source", "stock", "patched"):
        parser.add_argument("--" + tool, type=Path, required=tool not in ("stock", "patched"))
    for field in ("width", "height", "fps", "frames"):
        parser.add_argument("--" + field, type=int, required=True)
    parser.add_argument("--regime", required=True)
    parser.add_argument("--recipe", required=True, choices=RECIPES)
    parser.add_argument("--rates", nargs="+", type=int, required=True)
    parser.add_argument("--cuts", nargs="+", type=int, default=[], help="interior picture indices for direct helpers")
    parser.add_argument("--driver", type=Path, help="trusted helper_link example binary")
    parser.add_argument("--helper", type=Path, help="absolute approved codec CLI path")
    parser.add_argument("--helper-sha256", help="independently supplied SHA-256 of the helper")
    parser.add_argument("--smoke", action="store_true", help="candidate only, never a BD result")
    opts = parser.parse_args()
    if opts.recipe in PIPES:
        if not (opts.driver and opts.driver.is_absolute() and opts.helper and opts.helper.is_absolute()
                and re.fullmatch("[0-9a-f]{64}", opts.helper_sha256 or "")):
            parser.error("direct pipe recipes need absolute --driver, --helper and lowercase --helper-sha256")
        try:
            cut_plan(opts.cuts, opts.frames, opts.fps)
        except ValueError as exc:
            parser.error(str(exc))
    elif opts.driver or opts.helper or opts.helper_sha256 or opts.cuts:
        parser.error("helper options require an explicit pipe recipe")
    if not opts.smoke and (not opts.stock or not opts.patched or len(opts.rates) < 4):
        parser.error("supply stock and patched encbench programs and at least four rates")
    if not (opts.rates == sorted(set(opts.rates)) and 50 <= min(opts.rates) <= max(opts.rates) <= 100000
            and opts.width % 2 == opts.height % 2 == 0 and min(opts.width, opts.height, opts.frames) > 0
            and 1 <= opts.fps <= 120):
        parser.error("need ascending unique kbps, even geometry, positive frames and 1..120 fps")
    report = dict(regime=opts.regime, width=opts.width, height=opts.height, frames=opts.frames, fps=opts.fps,
                  recipe=opts.recipe, rates=opts.rates, cuts=opts.cuts, status="hold")
    try:
        with tempfile.TemporaryDirectory() as tmp:
            sweep(opts, Path(tmp), report)
    except (OSError, ValueError, subprocess.SubprocessError, KeyError) as exc:
        report["reason"] = str(exc)
    print(json.dumps(report, allow_nan=False))
    return int(report["status"] == "hold")


if __name__ == "__main__":
    raise SystemExit(main())
