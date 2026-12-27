"""Generate an offline SVT stream and exercise the Linux av1_reorder example."""
import argparse
import json
from pathlib import Path
import re
import tempfile

from encoder_oracle import COLOUR, digest, require, run


def decode(tool, path, decoder, first=None):
    cmd = [tool, "-v", "error", "-xerror", "-nostdin"]
    if first is not None:
        # Seek inside the sync picture, retaining any earlier preroll.
        cmd += ["-ss", str((first + 0.25) / 30), "-noaccurate_seek"]
    cmd += ["-c:v", decoder, "-i", path, "-map", "0:v:0", "-fps_mode", "passthrough"]
    if first is not None:
        cmd += ["-frames:v", "60"]
    out, log = run([*cmd, "-f", "framehash", "-hash", "sha256", "-"])
    require(not log.strip(), log[-512:])
    rows = [line.split(",") for line in out.decode().splitlines() if line and not line.startswith("#")]
    require(len(rows) == (240 if first is None else 60), "wrong decode length")
    require(all(re.fullmatch("[0-9a-f]{64}", row[-1].strip()) for row in rows), "bad decoder receipt")
    return [row[-1].strip() for row in rows]


def exercise(opts, folder):
    trial, movie, remux = (folder / path for path in ("trial.ivf", "movie.ivf", "remux.mp4"))
    for count, path in [(61, trial), (240, movie)]:
        _, log = run([opts.ffmpeg, "-nostdin", "-hide_banner", "-xerror", "-f", "lavfi", "-i",
                      "testsrc2=size=320x192:rate=30", "-frames:v", str(count), "-c:v", "libsvtav1",
                      "-preset", "10", "-crf", "19", "-g", "60", "-svtav1-params",
                      "lp=2:pred-struct=2:hierarchical-levels=4:enable-overlays=0", *COLOUR, "-f", "ivf", path])
        require("random access" in log.lower() and not re.search("error parsing|unknown option", log, re.I),
                "SVT did not report the requested random-access mode")
    _, trace = run([opts.ffmpeg, "-nostdin", "-hide_banner", "-i", movie, "-c", "copy",
                    "-bsf:v", "trace_headers", "-f", "null", "-"])
    hidden = len(re.findall(r"\bshow_frame\s+0\s+= 0\b", trace))
    repeats = len(re.findall(r"\bshow_existing_frame\s+1\s+= 1\b", trace))
    require(hidden and repeats, "the clip did not exercise hidden and repeat pictures")
    receipt, _ = run([opts.driver, trial, movie])
    require(b"accepted 61 trial and 240 movie pictures" in receipt, "missing host admission")
    run([opts.ffmpeg, "-nostdin", "-v", "error", "-xerror", "-i", movie, "-c", "copy", remux])
    baseline = decode(opts.ffmpeg, movie, "libdav1d")
    for decoder in ("libdav1d", "libaom-av1"):
        require(decode(opts.ffmpeg, remux, decoder) == baseline, f"{decoder} order or pixels differ")
        for first in range(0, 240, 60):
            require(decode(opts.ffmpeg, remux, decoder, first) == baseline[first:first + 60],
                    f"{decoder} seek mismatch at {first}")
    return dict(hidden=hidden, repeats=repeats, seeks=8, movie=digest(movie))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ffmpeg", type=Path, required=True)
    parser.add_argument("--driver", type=Path, required=True)
    opts = parser.parse_args()
    if not opts.ffmpeg.is_absolute() or not opts.driver.is_absolute():
        parser.error("supply absolute trusted tool paths")
    pins = [digest(opts.ffmpeg), digest(opts.driver)]
    with tempfile.TemporaryDirectory() as directory:
        result = exercise(opts, Path(directory))
    require(pins == [digest(opts.ffmpeg), digest(opts.driver)], "tool changed")
    print(json.dumps(dict(result, ffmpeg=pins[0], driver=pins[1], regime="offline SVT syntax and seek only")))
