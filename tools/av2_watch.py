"""One offline, Linux-only AV2 experiment. Never registers an export capability."""

import argparse
import contextlib
import hashlib
import json
import math
import os
from pathlib import Path
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import time

from codec_declarations import fingerprint


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def y4m(path):
    """Return geometry, display count and hash of unframed I420 in display order."""
    with path.open("rb") as stream:
        header = stream.readline(1025)
        require(header.startswith(b"YUV4MPEG2 ") and header.endswith(b"\n"), "invalid Y4M header")
        fields = {}
        for field in header.decode("ascii").split()[1:]:
            if field[0] in "WHFCI":
                require(field[0] not in fields, "duplicate Y4M field")
                fields[field[0]] = field[1:]
            require(field != "XCOLORRANGE=FULL", "need limited range")
        require(fields.keys() == set("WHFCI"), "incomplete Y4M header")
        width, height = int(fields["W"]), int(fields["H"])
        require(64 <= width <= 3840 and 64 <= height <= 2160 and not (width % 2 or height % 2),
                "need even dimensions in 64x64..3840x2160")
        require(fields["C"] in ("420", "420jpeg", "420mpeg2") and fields["I"] == "p"
                and fields["F"] == "30:1", "need progressive 30 fps 8-bit I420")
        size = width * height * 3 // 2
        samples = hashlib.sha256()
        count = 0
        while marker := stream.readline(1025):
            require(marker == b"FRAME\n" and count < 48, "unexpected frame header or more than 48 frames")
            frame = stream.read(size)
            require(len(frame) == size, "truncated Y4M picture")
            samples.update(frame)
            count += 1
        require(count >= 4, "need at least four pictures")
        return (width, height, count), samples.hexdigest()


def ivf(path, codec, geometry):
    with path.open("rb") as stream:
        header = stream.read(32)
        require(len(header) == 32, "truncated IVF header")
        magic, version, size, tag, w, h, rate, scale = struct.unpack_from("<4sHH4sHHII", header)
        require((magic, version, size, tag) == (b"DKIF", 0, 32, codec), "wrong IVF codec or header")
        require((w, h) == geometry[:2] and scale and rate == 30 * scale, "unexpected IVF dimensions or clock")
        length = os.fstat(stream.fileno()).st_size
        payload = 0
        while record := stream.read(12):
            require(len(record) == 12, "partial IVF record")
            n = int.from_bytes(record[:4], "little")
            require(n and n <= length - stream.tell(), "invalid IVF packet length")
            stream.seek(n, os.SEEK_CUR)
            payload += n
        require(payload, "empty IVF")
        return payload


def vmaf(report, count):
    frames = report["frames"]
    require(len(frames) == count, "incomplete VMAF run")
    scores = []
    for index, frame in enumerate(frames):
        score = frame["metrics"]["vmaf"]
        require(frame["frameNum"] == index and type(score) in (int, float)
                and math.isfinite(score) and 0 <= score <= 100, "invalid or misaligned VMAF score")
        scores.append(score)
    return sum(scores) / count


def match(target, encode):
    # Compare actual encodes only. Stop on a non-monotone bracket or a gap.
    lo, hi = 0, 63
    floor, ceiling = 0, 100
    while lo <= hi:
        crf = (lo + hi) // 2
        point = encode(crf)
        score = point["vmaf"]
        require(floor <= score <= ceiling, "AV1 quality reversed within search bracket")
        if abs(score - target) <= 0.5:
            return point
        if score > target:
            lo, ceiling = crf + 1, score
        else:
            hi, floor = crf - 1, score
    raise ValueError("no measured AV1 control within 0.5 VMAF")


@contextlib.contextmanager
def program(spec, cwd, deadline):
    path, expected = spec
    require(Path(path).is_absolute(), "tool path must be absolute")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as binary:
        fd = binary.fileno()
        mode = os.fstat(fd).st_mode
        require(stat.S_ISREG(mode) and mode & 0o111 and not mode & 0o6022, "require an immutable trusted executable")
        os.set_blocking(fd, True)
        require(binary.read(4) == b"\x7fELF", "require a native Linux tool")
        identity = fingerprint(binary)
        require(identity[0] == expected.lower(), "tool digest mismatch")

        def run(*args):
            start = time.monotonic()
            require(start < deadline, "probe budget exhausted")
            with subprocess.Popen([f"/proc/self/fd/{fd}", *args], pass_fds=(fd,), cwd=cwd,
                                  env={"LC_ALL": "C"}, start_new_session=True,
                                  stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.DEVNULL) as child:
                try:
                    status = child.wait(timeout=min(120, deadline - start))
                except BaseException:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(child.pid, signal.SIGKILL)
                    raise
            elapsed = time.monotonic() - start
            require(status == 0, f"{Path(path).name} failed ({status})")
            return elapsed

        yield run
        require(fingerprint(binary) == identity, "tool changed during probe")


def probe(args, result):
    require(sys.platform == "linux", "Linux runner required")
    deadline = time.monotonic() + 300
    with tempfile.TemporaryDirectory(dir=args.scratch) as tmp, contextlib.ExitStack() as stack:
        root = Path(tmp)
        svt, avm, ff = [stack.enter_context(program(spec, root, deadline))
                        for spec in (args.svtav2, args.avmdec, args.ffmpeg)]
        result["tool_sha256"] = {key: getattr(args, key)[1].lower() for key in ("svtav2", "avmdec", "ffmpeg")}
        source = root / "source.y4m"
        require(args.clip.is_file() and args.clip.stat().st_size <= 600_000_000, "need a short regular clip")
        with args.clip.open("rb") as stream:
            with source.open("wb") as copy:
                while block := stream.read(1 << 20):
                    require(copy.tell() + len(block) <= 600_000_000, "clip grew during capture")
                    copy.write(block)
        geometry, source_hash = y4m(source)
        result.update(geometry=geometry, i420_sha256=source_hash)

        def ffmpeg(*argv):
            return ff("-nostdin", "-v", "error", "-xerror", *argv)

        def measure(decoded):
            require(y4m(root / decoded)[0] == geometry, "decoded geometry or frame count changed")
            log = root / "scores.json"
            log.unlink(missing_ok=True)
            ffmpeg("-i", decoded, "-i", source.name, "-lavfi",
                   "libvmaf=model=version=vmaf_v0.6.1:log_fmt=json:log_path=scores.json", "-f", "null", "-")
            return vmaf(json.loads(log.read_text()), geometry[2])

        options = ("-i", source.name, "--preset", "5", "--crf", "140")
        result["stage"] = "svtav2 configuration"
        svt(*options, "-b", "config.ivf", "--check-config")
        result["stage"] = "AV2 encode and reconstruction"
        elapsed = svt(*options, "-b", "av2.ivf")
        size = ivf(root / "av2.ivf", b"AV02", geometry)
        svt(*options, "-b", "verify.ivf", "-o", "recon.yuv")
        require(digest(root / "av2.ivf") == digest(root / "verify.ivf"), "AV2 encode changed under reconstruction")
        result["stage"] = "AV2 reference decode"
        avm("-o", "av2.y4m", "av2.ivf")
        decoded, reconstruction = y4m(root / "av2.y4m")
        require(decoded == geometry and reconstruction == digest(root / "recon.yuv"), "AVM reconstruction mismatch")
        result["stage"] = "AV2 VMAF"
        candidate = dict(preset=5, crf=140, payload_bytes=size, seconds=elapsed, vmaf=measure("av2.y4m"))
        result.update(av2=candidate, av1_trials=[], stage="AV1 control")

        def control(crf):
            elapsed = ffmpeg("-y", "-i", source.name, "-c:v", "libsvtav1", "-preset", "8",
                             "-crf", str(crf), "-f", "ivf", "av1.ivf")
            size = ivf(root / "av1.ivf", b"AV01", geometry)
            ffmpeg("-y", "-c:v", "libdav1d", "-i", "av1.ivf", "-fps_mode", "passthrough", "av1.y4m")
            point = dict(preset=8, crf=crf, payload_bytes=size, seconds=elapsed, vmaf=measure("av1.y4m"))
            result["av1_trials"].append(point)
            return point

        baseline = match(candidate["vmaf"], control)
        result.update(stage="measured", av1=baseline, speed=baseline["seconds"] / candidate["seconds"],
                      payload_ratio=candidate["payload_bytes"] / baseline["payload_bytes"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("clip", type=Path)
    parser.add_argument("--scratch", required=True, type=Path)
    for name in ("svtav2", "avmdec", "ffmpeg"):
        parser.add_argument("--" + name, required=True, nargs=2, metavar=("PATH", "SHA256"))
    args = parser.parse_args()
    result = dict(schema="av2-watch-v1", eligible_for_export=False, stage="admission")
    try:
        probe(args, result)
    except (ValueError, OSError, KeyError, TypeError, subprocess.SubprocessError) as error:
        result.update(status="HOLD", reason=str(error))
        result.pop("speed", None)
        result.pop("payload_ratio", None)
        print(json.dumps(result, allow_nan=False))
        return 1
    print(json.dumps(dict(result, status="measured"), allow_nan=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
