"""Linux helper_link parameter and seam oracle. No speed or quality claim."""
import argparse
from fractions import Fraction
import hashlib
from itertools import accumulate
import json
from pathlib import Path
import re
import resource
import time
import subprocess
import tempfile

from check_transport import pictures
from encoder_oracle import digest, require, run

W, H = 320, 192
NUM, DEN = 30000, 1001
RATE, GOP = 500, 12
CODECS = {"svt-av1-offline": "av1", "ffmpeg-x265": "hevc", "ffmpeg-x265-10": "hevc", "kvazaar": "hevc",
          "ffmpeg-aom-rt8": "av1", "svt-av1": "av1", "aom-av1-good6": "av1"}


def shot(recipe, seed, count):
    """Own generated limited-range planes, varying both spatial and temporal detail."""
    data = bytearray()
    for index, (y, u, v) in enumerate(pictures(W, H, count)):
        y = bytearray(y)
        for row in range(H):
            x = (seed * 13 + index * 5 + row * (seed % 4)) % (W - 32)
            y[row * W + x:row * W + x + 32] = bytes([20 + 10 * seed]) * 32
        if recipe.startswith("ffmpeg-x265"):
            uv = bytearray(len(u) * 2)
            uv[::2], uv[1::2] = u, v
            planes = y + uv
            if recipe.endswith("-10"):
                packed = bytearray(len(planes) * 2)
                packed[1::2] = planes
                packed[::2] = bytes([64 * (seed % 4)]) * len(planes)
                planes = packed
            data.extend(planes)
        else:
            data.extend(y + u + v)
    return bytes(data)


def inspect(info, recipe, lengths):
    stream, = info["streams"]
    depth = 10 if recipe.endswith("-10") else 8
    fmt = "yuv420p10le" if depth == 10 else "yuv420p"
    require((stream["codec_name"], stream["width"], stream["height"], stream["pix_fmt"]) ==
            (CODECS[recipe], W, H, fmt), "changed codec, geometry or depth")
    require([stream[k] for k in ("color_range", "color_space", "color_transfer", "color_primaries")] ==
            ["tv", "bt709", "bt709", "bt709"], "missing or changed limited BT.709 tags")
    config = stream["extradata_hash"]
    require(re.fullmatch("SHA256:[0-9a-f]{64}", config) and int(stream["extradata_size"]) > 0,
            "missing configuration digest")
    tick = Fraction(stream["time_base"])
    step = Fraction(DEN, NUM)
    require(int(stream["duration_ts"]) * tick == sum(lengths) * step, "incorrect video duration")
    starts = set(accumulate([0, *lengths[:-1]]))
    packets = info["packets"]
    require(len(packets) == sum(lengths), "missing or extra samples")
    for i, packet in enumerate(packets):
        require(packet["pts"] == packet["dts"] and packet["pts"] * tick == i * step
                and packet["duration"] * tick == step, f"broken clock at {i}")
        require(("K" in packet["flags"]) == (i in starts), f"wrong sync map at {i}")
        require(int(packet["size"]) > 0 and re.fullmatch("SHA256:[0-9a-f]{64}", packet["data_hash"]),
                f"missing packet digest at {i}")
    return config, [p["data_hash"] for p in packets]


def decode(ffmpeg, path, count, start=None):
    cmd = [ffmpeg, "-nostdin", "-v", "error", "-xerror"]
    if start is not None:
        # Seek just inside the sync picture. Keep preroll so a demuxer
        # landing at an earlier key cannot conceal it by discarding frames.
        cmd += ["-ss", f"{(start + 0.25) * DEN / NUM:.9f}", "-noaccurate_seek"]
    cmd += ["-i", path, "-map", "0:v:0", "-fps_mode", "passthrough"]
    if start is not None:
        cmd += ["-frames:v", str(count)]
    out, log = run([*cmd, "-f", "framehash", "-hash", "sha256", "-"])
    require(not log.strip(), log[-512:])
    hashes = [line.split(",")[-1].strip() for line in out.decode().splitlines() if line and not line.startswith("#")]
    require(len(hashes) == count and all(re.fullmatch("[0-9a-f]{64}", h) for h in hashes),
            f"short, long or invalid decode at {start}")
    return hashes


def child_cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def render(opts, folder, shots, lengths, reused, report):
    src, dst = folder / "input.raw", folder / "output.mp4"
    dst.unlink(missing_ok=True)
    with src.open("wb") as f:
        for data in shots:
            f.write(data)
    cuts = ",".join(map(str, accumulate(lengths[:-1]))) or "-"
    api = f"{opts.recipe}@sha256:{opts.helper_sha256}"
    count = sum(lengths)
    offline = opts.recipe == "svt-av1-offline"
    control = "q70" if offline else str(RATE)
    cpu = child_cpu()
    start = time.monotonic_ns()
    out, log = run([opts.driver, api, opts.helper, src, dst, str(W), str(H), str(NUM), str(DEN),
                  str(count), control, str(60 if offline else GOP), cuts])
    elapsed = time.monotonic_ns() - start
    report.setdefault("driver_runs", []).append(dict(
        frames=count, shots=len(lengths), expected_reuse=reused, wall_ns=elapsed, cpu_seconds=child_cpu() - cpu))
    if offline:
        require(log.strip() == f"prediction=random-access rate_mode=crf cuts={cuts}", "wrong offline policy")
    label = control if offline else f"k{RATE}"
    depth = 10 if opts.recipe.endswith("-10") else 8
    receipt = f"{api} {label} {W}x{H} b{depth} frames={count} reused={reused}"
    require(out.strip() == receipt.encode(), f"wrong route or reuse count, expected {receipt}")
    metadata, log = run([opts.ffprobe, "-v", "error", "-show_streams", "-show_packets",
                         "-show_data_hash", "sha256", "-of", "json", dst])
    require(not log.strip(), log[-512:])
    config, packets = inspect(json.loads(metadata), opts.recipe, lengths)
    return config, packets, decode(opts.ffmpeg, dst, count)


def exercise(opts, folder, report):
    minimum = 33 if opts.recipe == "svt-av1-offline" else 3
    lengths = [minimum + i % 8 for i in range(20)]
    raw = [shot(opts.recipe, i, n) for i, n in enumerate(lengths)]
    # Change one byte of the last chroma code. A lossy encoder may
    # quantize away this edit, so the reuse receipt is essential.
    raw.append(raw[0][:-1] + bytes([raw[0][-1] ^ 1]))
    lengths.append(lengths[0])
    raw.append(raw[1][:len(raw[1]) // lengths[1] * (lengths[1] - 1)])
    lengths.append(lengths[1] - 1)
    report["sources"] = [hashlib.sha256(data).hexdigest() for data in raw]
    require(len(set(report["sources"])) == len(raw), "duplicate control")
    controls = []
    report["configs"] = []
    for data, count in zip(raw, lengths):
        config, packets, frames = render(opts, folder, [data], [count], 0, report)
        report["configs"].append(config)
        require(config == report["configs"][0], "independent shot configuration differs")
        controls.append((packets, frames))
    # Repeat A after B, then after a shorter B. Include a one-byte
    # variant of A for which a stale hit must fail the receipt check.
    order = [0, 1, 0, 21, 0, 20, *range(2, 20), *range(20), *range(7)]
    counts = [lengths[i] for i in order]
    reused = sum(counts) - sum(lengths)
    config, packets, frames = render(opts, folder, (raw[i] for i in order), counts, reused, report)
    require(config == report["configs"][0], "linked configuration differs")
    report.update(pictures=sum(counts), reused=reused, seeks=0)
    start = 0
    for i in order:
        end = start + lengths[i]
        expected_packets, expected_frames = controls[i]
        require(packets[start:end] == expected_packets, f"packet change at {start}")
        require(frames[start:end] == expected_frames, f"decode change at {start}")
        if start:
            actual = decode(opts.ffmpeg, folder / "output.mp4", lengths[i], start)
            require(actual == expected_frames, f"seek mismatch at {start}")
            report["seeks"] += 1
        start = end


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for tool in ("driver", "helper", "ffmpeg", "ffprobe"):
        parser.add_argument("--" + tool, type=Path, required=True)
    parser.add_argument("--recipe", choices=CODECS, required=True)
    parser.add_argument("--helper-sha256", required=True)
    opts = parser.parse_args()
    tools = {key: value for key, value in vars(opts).items() if isinstance(value, Path)}
    if not all(p.is_absolute() for p in tools.values()):
        parser.error("supply trusted absolute tool paths")
    report = dict(recipe=opts.recipe, status="hold", regime="synthetic Linux helper joins",
                  width=W, height=H, rate=[NUM, DEN])
    if opts.recipe == "svt-av1-offline":
        report.update(quality=70, keyint=60)
    else:
        report.update(kbps=RATE, keyint=GOP)
    try:
        report["pins"] = {key: digest(path) for key, path in tools.items()}
        require(report["pins"]["helper"] == opts.helper_sha256, "helper pin mismatch")
        with tempfile.TemporaryDirectory() as tmp:
            exercise(opts, Path(tmp), report)
        require(report["pins"] == {key: digest(path) for key, path in tools.items()}, "tool changed")
        report["status"] = "verified FFmpeg joins only"
    except (OSError, ValueError, KeyError, TypeError, ZeroDivisionError, subprocess.SubprocessError) as exc:
        report["reason"] = str(exc)
    print(json.dumps(report))
    return int(report["status"] == "hold")


if __name__ == "__main__":
    raise SystemExit(main())
