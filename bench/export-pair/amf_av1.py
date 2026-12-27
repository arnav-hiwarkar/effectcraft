"""Opt-in AV1 encode-only experiment. Never emits an Auto calibration."""
import json
from pathlib import Path
import subprocess
import tempfile

import numpy as np

from main10_rd import payload

COLOR = ["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]


def amf_options(bframes, analysis, depth):
    # AMD AV1 API: QVBR/HQVBR/HQCBR implicitly require 8-bit PA.
    # Keep peak VBR across the ablations and never retry with less precision.
    if depth not in (8, 10) or (depth == 10 and analysis):
        raise ValueError("PreAnalysis requires 8-bit NV12")
    b = "2" if bframes else "0"
    return ["-c:v", "av1_amf", "-usage", "transcoding", "-preset", "quality",
            "-rc", "vbr_peak", "-max_b_frames", b, "-bf", b,
            "-preanalysis", str(int(analysis)), "-aq_mode", "caq" if analysis else "none",
            "-pix_fmt", "+nv12" if depth == 8 else "+p010le"] + (
                ["-pa_lookahead_buffer_depth", "40"] if analysis else [])


def encode(source, movie, fmt, w, h, rate, options):
    cmd = ["ffmpeg", "-nostdin", "-hide_banner", "-v", "warning", "-xerror",
           "-f", "rawvideo", "-pixel_format", fmt, "-video_size", f"{w}x{h}",
           "-framerate", "30", "-i", source, *options, "-g", "120",
           "-b:v", f"{rate}k", "-maxrate", f"{2*rate}k", "-bufsize", f"{2*rate}k",
           *COLOR, movie]
    # A driver can clamp unsupported settings while still returning success.
    result = subprocess.run(cmd, capture_output=True, timeout=600)
    if result.returncode or result.stderr.strip():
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


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as td:
        print(json.dumps(dict(p010_delta=probe(Path(td)), automatic=False)))
