"""Paired CPU export receipts. Each job runs in a new process."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import time

SCENES = ("moving", "matte", "matte-blur", "motion-blur", "matte-screen", "adjust",
          "pre-blur", "pre-echo", "hidden", "exposed", "cards", "title")
# During frames 12–23 the moving solid covers its whole matte. Keep the
# transition and the following exposed edge in both runs.
SMOKE = [(scene, "raw", 960, 540, 24 if scene.startswith("matte") else 4) for scene in SCENES]
SMOKE += [
    ("demo", "h264", 1920, 1080, 3),
    ("alpha", "raw", 641, 359, 5),
    ("cards", "raw", 3840, 2160, 2),
    ("footage", "h264", 640, 360, 6),
    ("moving", "av1", 320, 180, 6),
    ("moving", "hevc", 640, 360, 6),
    ("moving", "main10", 640, 360, 6),
    ("alpha", "prores", 640, 360, 6),
    ("cards", "h264", 960, 540, 24),
]
FULL = [(scene, "raw", 1920, 1080, 24 if scene.startswith("matte") else 12) for scene in SCENES] + SMOKE[len(SCENES):]


# Hold scene, geometry and frame range fixed across each delivery contrast.
DELIVERY = [
    (scene, codec, width, height, frames)
    for scene, width, height, frames, codecs in (
        ("hidden", 960, 540, 4, ("raw", "h264")),
        ("exposed", 960, 540, 4, ("raw", "h264")),
        ("demo", 1920, 1080, 6, ("raw", "h264")),
        ("moving", 640, 360, 12, ("raw", "h264", "hevc", "av1")),
        ("alpha", 640, 360, 12, ("raw", "prores")),
    )
    for codec in codecs
]


# Cover the remaining smoke scenes without repeating the short delivery screen.
# Inherit the smoke matte transition windows and keep both cards resolutions.
_DELIVERY_SCENES = {case[0] for case in DELIVERY}
DELIVERY_EXTRA = [
    (scene, codec, width, height, frames)
    for scene, source, width, height, frames in SMOKE
    if (source == "raw" or scene == "footage") and scene not in _DELIVERY_SCENES
    for codec in ("raw", "h264")
]


def add_suite_args(parser):
    suite = parser.add_mutually_exclusive_group()
    suite.add_argument("--full", action="store_true")
    suite.add_argument("--delivery", action="store_const", const=DELIVERY,
                       help="pair raw controls with compressed exports of the same frames")
    suite.add_argument("--delivery-extra", dest="delivery", action="store_const", const=DELIVERY_EXTRA,
                       help="pair raw and H.264 for the remaining smoke scenes")
    parser.add_argument("--codecs-only", action="store_true")


def selected_cases(args):
    cases = args.delivery or (FULL if args.full else SMOKE)
    return [case for case in cases if not args.codecs_only or case[1] != "raw"]


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def valid_sha256(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def validate_stream(info, geometry, codec, alpha):
    expected = {"main10": "hevc", "hevc-cq": "hevc", "raw": "rawvideo"}.get(codec, codec)
    pix = info.get("pix_fmt") if isinstance(info, dict) else None
    if not isinstance(pix, str) or not pix.strip():
        raise ValueError(f"missing pixel format {info}")
    if (type(info.get("width")) is not int or type(info.get("height")) is not int
            or (info["width"], info["height"]) != geometry or info.get("codec_name") != expected):
        raise ValueError(f"stream mismatch {info}")
    if codec == "main10" and pix not in ("yuv420p10le", "yuv420p10be", "p010le", "p010be"):
        raise ValueError(f"unsupported Main10 pixel format {pix}")
    if alpha and not pix.startswith(("argb", "rgba", "bgra", "abgr", "yuva", "gbrap")):
        raise ValueError(f"missing alpha {pix}")
    return pix


def decode(path, geometry, codec, alpha, *, silent=False):
    # A shared audio track can pass both movie-byte and picture comparisons.
    selection = [] if silent else ["-select_streams", "v:0"]
    fields = "width,height,pix_fmt,codec_name" + (",codec_type" if silent else "")
    probe = subprocess.check_output([
        "ffprobe", "-v", "error", *selection, "-of", "json",
        "-show_entries", f"stream={fields}", path,
    ], timeout=90)
    streams = json.loads(probe).get("streams")
    if silent:
        if not isinstance(streams, list) or not streams:
            raise ValueError(f"{path.stem}: missing stream inventory")
        for stream in streams:
            if not isinstance(stream, dict) or stream.get("codec_type") not in (
                    "video", "audio", "subtitle", "data", "attachment"):
                raise ValueError(f"{path.stem}: missing or unknown stream type")
            if stream["codec_type"] == "audio":
                raise ValueError(f"{path.stem}: unexpected audio stream")
        streams = [s for s in streams if s["codec_type"] == "video"][:1]
        if not streams:
            raise ValueError(f"{path.stem}: missing video stream")
    info, = streams
    pix = validate_stream(info, geometry, codec, alpha)
    # Preserve native depth and alpha, and require every decoded frame.
    out = subprocess.check_output([
        "ffmpeg", "-v", "error", "-xerror", "-threads", "1", "-i", path, "-map", "0:v:0",
        "-fps_mode", "passthrough", "-threads", "1", "-pix_fmt", pix, "-f", "framehash", "-hash", "sha256", "-",
    ], text=True, timeout=180)
    hashes = [line.split(",")[-1].strip() for line in out.splitlines() if not line.startswith("#")]
    if not all(map(valid_sha256, hashes)):
        raise ValueError("invalid decoded frame SHA-256")
    return info, hashes


def job_env(threads, *, tessera=False):
    env = {k: v for k, v in os.environ.items() if not k.startswith("EFFECTCRAFT_")}
    env["RAYON_NUM_THREADS"] = str(threads)
    if tessera:
        env["EFFECTCRAFT_TESSERA"] = "1"
    return env


def cpu_metrics(row):
    """Use the same process boundary for CPU and elapsed time, including startup."""
    return dict(process_cpu_ms_per_frame=1000 * row["cpu_s"] / row["case"][-1],
                process_average_cores=row["cpu_s"] / row["process_s"])


# Linux guest time is already charged to user/nice. Stop at steal.
CPU_FIELDS = ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal")
SWAP_FIELDS = ("pswpin", "pswpout")


def host_snapshot(proc=Path("/proc")):
    with (proc / "stat").open() as f:
        fields = f.readline().split()
    if fields[:1] != ["cpu"]:
        raise ValueError("missing aggregate CPU counters")
    counters = dict(zip(CPU_FIELDS, map(int, fields[1:9]), strict=True))
    with (proc / "vmstat").open() as f:
        for key, value in map(str.split, f):
            if key in SWAP_FIELDS:
                counters[key] = int(value)
    if not all(key in counters for key in SWAP_FIELDS) or min(counters.values()) < 0:
        raise ValueError("invalid host counters")
    return counters


def peak_kib(usage):
    # Darwin reports bytes. Linux already reports KiB.
    return (usage.ru_maxrss + 1023) // 1024 if sys.platform == "darwin" else usage.ru_maxrss


def mac_usage(usage):
    if sys.platform != "darwin":
        raise ValueError("Mac counters require Darwin")
    return dict(max_rss_bytes=usage.ru_maxrss, user_s=usage.ru_utime,
                system_s=usage.ru_stime, minor_faults=usage.ru_minflt,
                major_faults=usage.ru_majflt, voluntary_switches=usage.ru_nvcsw,
                involuntary_switches=usage.ru_nivcsw)


def measure(exe, case, root, threads, *, tessera=False, inspect_raw=None, overrides=None,
            prefix=(), host_counters=False, mac_counters=False):
    scene, codec, w, h, n = case
    suffix = "mov" if codec in ("raw", "prores") else "mp4"
    env = job_env(threads, tessera=tessera)
    env.update(overrides or {})
    with tempfile.TemporaryDirectory(dir=root) as work:
        movie = Path(work) / f"render.{suffix}"
        with tempfile.TemporaryFile(dir=work) as log:
            if host_counters:
                before = host_snapshot()
            start = time.monotonic()
            with subprocess.Popen([*prefix, exe, *map(str, case), movie], stdout=log, stderr=log, env=env) as p:
                try:
                    while True:
                        pid, status, usage = os.wait4(p.pid, os.WNOHANG)
                        if pid:
                            p.returncode = os.waitstatus_to_exitcode(status)
                            break
                        if time.monotonic() - start > 300:
                            raise TimeoutError(case)
                        time.sleep(0.005)
                finally:
                    if p.returncode is None:
                        p.kill()
            elapsed = time.monotonic() - start
            extra = {}
            if host_counters and not p.returncode:
                after = host_snapshot()
                extra["host_delta"] = {key: after[key] - value for key, value in before.items()}
            log.seek(0)
            report = log.read().decode(errors="replace")
        if p.returncode:
            raise RuntimeError(f"exit {p.returncode}: {report[-1500:]}")
        rw, rh, frames, size, wall, render, encode = report.strip().splitlines()[-1].split()
        if (int(rw), int(rh), int(frames), int(size)) != (w, h, n, movie.stat().st_size):
            raise ValueError(f"unexpected report {report[-500:]}")
        if mac_counters:
            extra["mac_usage"] = mac_usage(usage)
        info, hashes = decode(movie, (w, h), codec, scene == "alpha")
        if len(hashes) != n:
            raise ValueError(f"decoded {len(hashes)} of {n}")
        if scene == "gop-motion":
            from seek import probe

            _, times, keys = probe(movie)
            if len(times) != n or any(t * 30 != i for i, t in enumerate(times)):
                raise ValueError("expected a zero-based 30 fps GOP timeline")
            extra["sync_frames"] = keys
            extra["gop_open"] = [line for line in report.splitlines() if line.startswith("gop_open ")]
        if inspect_raw is not None:
            if codec != "raw" or info["pix_fmt"] != "rgb24":
                raise ValueError("transition check requires native RGB24")
            extra["transitions"] = inspect_raw(movie, case, hashes)
        return dict(**extra, wall_s=float(wall), render_s=float(render),
                    encode_s=None if encode == "None" else float(encode[5:-1]),
                    process_s=elapsed, cpu_s=usage.ru_utime + usage.ru_stime,
                    max_rss_kib=peak_kib(usage), size=int(size), file_sha256=digest(movie),
                    video=info, frames_sha256=hashes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    parser.add_argument("binaries", nargs="+", type=Path)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--cpu", action="store_true", help="include process CPU milliseconds per frame and average core use")
    parser.add_argument("--mac-counters", action="store_true",
                        help="include Darwin wait4 process counters per export")
    parser.add_argument("--host-counters", action="store_true",
                        help="capture Linux CPU tick and swap page deltas around each process")
    add_suite_args(parser)
    args = parser.parse_args()
    if args.mac_counters and (sys.platform != "darwin" or args.host_counters):
        parser.error("--mac-counters requires Darwin without Linux --host-counters")
    bins = [(p.resolve(strict=True), digest(p)) for p in args.binaries]
    if args.repeat < 1 or args.threads < 1 or len({p.name for p, _ in bins}) != len(bins):
        parser.error("positive repeat and threads, unique binary names required")
    failed = False
    with args.results.open("x") as receipts:
        for i, case in enumerate(selected_cases(args)):
            for rep in range(args.repeat):
                for exe, sha in bins[::(-1 if (rep + i) % 2 else 1)]:
                    row = dict(case=case, rep=rep, binary=exe.name, sha256=sha,
                               threads=args.threads, load=os.getloadavg())
                    try:
                        row.update(measure(exe, case, args.results.parent, args.threads,
                                           host_counters=args.host_counters, mac_counters=args.mac_counters))
                        if args.cpu:
                            row.update(cpu_metrics(row))
                    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as err:
                        row["error"] = str(err)
                        failed = True
                    print(json.dumps(row), file=receipts, flush=True)
                    print(*case, rep, exe.name, row.get("wall_s", row.get("error")), flush=True)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
