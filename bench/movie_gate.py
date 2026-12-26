"""Independent movie checks for the fork benchmark, outside the timed interval."""

import hashlib
import json
import math
import re
import subprocess
from fractions import Fraction
from pathlib import Path


class Rejected(ValueError):
    pass


def require(ok, why):
    if not ok:
        raise Rejected(why)


def run(tool, *args, stdin=None):
    result = subprocess.run(
        [tool, "-v", "warning", *args], capture_output=True, text=True,
        timeout=900, check=True, stdin=stdin,
    )
    require(not result.stderr.strip(), f"{tool} diagnostic: {result.stderr[:500]}")
    return result.stdout


def probe(path, *args):
    return json.loads(run("ffprobe", "-of", "json", *args, str(Path(path).resolve(strict=True))))


def framehash(path, track, *options, seek=None):
    """Preserve the decoder's native planes. Return (bytes, SHA256) per output frame."""
    start = [] if seek is None else ["-ss", seek, "-noaccurate_seek"]
    lines = run(
        "ffmpeg", "-nostdin", "-xerror", "-err_detect", "explode",
        *start, "-i", str(Path(path).resolve(strict=True)), "-map", track,
        *options, "-f", "framehash", "-hash", "sha256", "-",
    )
    hashes = []
    for line in lines.splitlines():
        if line.startswith("#"):
            continue
        stream, _, _, _, size, digest = map(str.strip, line.split(","))
        require(stream == "0" and int(size) > 0 and len(bytes.fromhex(digest)) == 32,
                "invalid framehash")
        hashes.append((int(size), digest))
    require(hashes, f"no frames decoded on {track}")
    return hashes


def video_hashes(path, pix_fmt, seek=None):
    return framehash(path, "0:v:0", "-fps_mode", "passthrough", "-c:v", "rawvideo",
                     "-threads:v", "1", "-pix_fmt", "+" + pix_fmt, seek=seek)


def check_reconstruction(raw, hashes):
    """raw is unpadded, display order and native pixel format, from the encoder."""
    checked = hashlib.sha256()
    with Path(raw).open("rb") as source:
        for i, (n, digest) in enumerate(hashes):
            frame = source.read(n)
            require(len(frame) == n and hashlib.sha256(frame).hexdigest() == digest,
                    f"reconstruction mismatch at frame {i}")
            checked.update(frame)
        require(not source.read(1), "extra reconstruction bytes")
    return checked.hexdigest()


def rational(value):
    require(isinstance(value, str) and re.fullmatch(r"-?[0-9]+(?:/[1-9][0-9]*)?", value),
            "expected exact rational string")
    return Fraction(value)


def audio_hashes(path, stream, frames, plan):
    for key in ("codec_name", "sample_rate", "channels"):
        require(stream[key] == plan[key], f"audio {key}")
    rate = int(plan["sample_rate"])
    tb = rational(stream.get("time_base"))
    start = rational(plan["start"])
    require(rate > 0 and tb > 0, "audio clock")
    samples = 0
    for frame in frames:
        require(frame["pts"] * tb == start + Fraction(samples, rate), "audio gap or offset")
        require(frame["nb_samples"] > 0, "empty audio frame")
        samples += frame["nb_samples"]
    require(samples == plan["samples"] > 0, "audio duration")
    # One digest over the decoded stream is independent of decoder packet boundaries.
    pcm = run("ffmpeg", "-nostdin", "-xerror", "-err_detect", "explode", "-i",
              str(Path(path).resolve(strict=True)), "-map", "0:a:0", "-c:a", "pcm_f64le",
              "-f", "hash", "-hash", "sha256", "-").strip()
    require(re.fullmatch("SHA256=[0-9a-f]{64}", pcm)
            and pcm != "SHA256=" + hashlib.sha256().hexdigest(), "empty or invalid PCM")
    return pcm


VIDEO_KEYS = ("codec_name", "width", "height", "pix_fmt", "color_primaries",
              "color_transfer", "color_space", "color_range", "sample_aspect_ratio")


def inspect_movie(path, plan, recon=None, expected_recon=None):
    """Return decoded hashes. Caller must keep a missing reconstruction out of acceptance."""
    data = probe(path, "-show_streams", "-show_frames", "-show_entries",
                 "stream:frame=stream_index,pts,duration,pkt_duration,key_frame,width,height,"
                 "pix_fmt,nb_samples,color_range,color_space,color_transfer,color_primaries")
    streams = data["streams"]
    video = [s for s in streams if s["codec_type"] == "video"]
    audio = [s for s in streams if s["codec_type"] == "audio"]
    has_audio = plan["audio"] is not None
    require(len(video) == 1 and len(audio) == int(has_audio)
            and len(streams) == 1 + int(has_audio), "unexpected track layout")
    stream = video[0]
    for key in VIDEO_KEYS:
        expected = plan[key]
        require(expected not in (None, "", "unknown", "unspecified", "N/A")
                and stream.get(key) == expected, f"video {key}")
    require(not stream.get("side_data_list"), "unsupported video side data")
    frames = [f for f in data["frames"] if f["stream_index"] == stream["index"]]
    require(len(frames) == plan["frames"] > 0, "video frame count")
    tb = rational(stream.get("time_base"))
    fps = rational(plan["fps"])
    require(fps > 0 and rational(stream.get("avg_frame_rate")) == fps, "video fps")
    period = 1 / fps
    require(tb > 0 and frames[0]["key_frame"], "video start")
    for i, frame in enumerate(frames):
        require(frame["pts"] * tb == i * period, f"video PTS at {i}")
        duration = frame.get("duration", frame.get("pkt_duration"))
        require(duration and duration * tb == period, f"video duration at {i}")
        for key in ("width", "height", "pix_fmt", "color_range", "color_space",
                    "color_transfer", "color_primaries"):
            require(frame.get(key) == plan[key], f"frame {i} {key}")
    if "duration_ts" in stream:
        require(stream["duration_ts"] * tb == len(frames) * period, "track duration")
    linear = video_hashes(path, plan["pix_fmt"])
    require(len(linear) == len(frames), "independent decode count")
    if recon is not None:
        checked = check_reconstruction(recon, linear)
        require(expected_recon is None or checked == expected_recon, "wrong reconstruction")
    else:
        require(expected_recon is None, "missing reconstruction")

    # Select a later keyframe. Verify the demuxer actually starts there, then disable
    # accurate seeking so a decode from frame zero cannot masquerade as random access.
    keys = [i for i, f in enumerate(frames) if i and f["key_frame"]]
    require(keys, "seek unverified: single GOP or missing non-initial random access point")
    k = min(keys, key=lambda i: abs(2 * i - len(frames)))
    micros = math.ceil(k * period * 1_000_000)
    seek = f"{micros // 1_000_000}.{micros % 1_000_000:06}"
    packets = probe(path, "-select_streams", "v:0", "-show_packets", "-read_intervals",
                    seek + "%+#1", "-show_entries", "packet=pts,flags")["packets"]
    require(len(packets) == 1 and "K" in packets[0]["flags"]
            and packets[0]["pts"] == frames[k]["pts"], "demux did not seek to RAP")
    require(video_hashes(path, plan["pix_fmt"], seek) == linear[k:], "seek mismatch")
    pcm = None
    if audio:
        samples = [f for f in data["frames"] if f["stream_index"] == audio[0]["index"]]
        pcm = audio_hashes(path, audio[0], samples, plan["audio"])
    return linear, pcm
