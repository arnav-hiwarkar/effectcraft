"""Judge one hardware movie against a software quality ladder of the same pictures.

A speedup between two encoders set to the same bitrate says nothing when one of
them cannot spend it. This reads the QP each picture was really coded at and
finds what software needs for the same decoded quality. It approves nothing:
an installed table still needs hardware_table.py and software-bd --hw-table.
"""
import argparse
import json
import math
from pathlib import Path
import re
import subprocess

PLANES = ("y", "u", "v")


def slice_qps(text):
    """First-slice QP of each picture, from ffmpeg's trace_headers output."""
    base, first, result = None, False, []
    for line in text.splitlines():
        # The initial QP is one field of the picture parameter set in both codecs.
        if m := re.search(r"\b(?:pic_)?init_qp_minus26\b.* = (-?\d+)$", line):
            base = 26 + int(m[1])
        elif m := re.search(r"\b(?:first_slice_segment_in_pic_flag|first_mb_in_slice)\b.* = (\d+)$", line):
            # HEVC flags the first slice with 1, H.264 addresses it as macroblock 0.
            first = m[1] == ("1" if "segment" in m[0] else "0")
        elif first and (m := re.search(r"\bslice_qp_delta\b.* = (-?\d+)$", line)):
            if base is None:
                raise ValueError("slice before its picture parameters")
            result.append(base + int(m[1]))
            first = False
    return result


def rate_exhausted(qps, payload, fps, kbps):
    """Whether asking for more bitrate has stopped buying quality.

    True when the encoder left over half its budget unspent while holding
    nearly every picture within two steps of its own lowest QP. Points above
    this one repeat it, so a bitrate sweep cannot reach a better picture.
    """
    if not qps or payload <= 0 or kbps <= 0:
        raise ValueError("empty movie or budget")
    spent = payload * 8 * fps / len(qps) / 1000
    near = sum(q <= min(qps) + 2 for q in qps)
    return spent < kbps / 2 and near >= .9 * len(qps)


def at_quality(ladder, quality, field):
    """`field` where a rising ladder of (quality, values) reaches `quality`.

    Log-linear between the two neighbouring points. Outside the measured
    range there is no answer, so return None rather than extend the curve.
    """
    if any(a[0] >= b[0] or a[1]["bytes"] >= b[1]["bytes"] for a, b in zip(ladder, ladder[1:])):
        raise ValueError("ladder does not rise in both quality and bytes")
    for (low, a), (high, b) in zip(ladder, ladder[1:]):
        if low <= quality <= high:
            t = (quality - low) / (high - low)
            return math.exp((1 - t) * math.log(a[field]) + t * math.log(b[field]))
    return None


def verdict(point, ladder, limit=1.15):
    """Byte ratio and software encoder time at the point's quality in each plane.

    The worst plane decides. `limit` is the H15 byte budget for a fast preset.
    """
    ladder = sorted(ladder, key=lambda row: row["bytes"])
    planes = {}
    for plane in PLANES:
        curve = [(row["psnr"][plane], row) for row in ladder]
        size = at_quality(curve, point["psnr"][plane], "bytes")
        planes[plane] = size and dict(byte_ratio=point["bytes"] / size,
                                      software_us=at_quality(curve, point["psnr"][plane], "us"))
    if None in planes.values():
        return dict(result="hold", reason="quality outside the software ladder", planes=planes)
    worst = max(p["byte_ratio"] for p in planes.values())
    return dict(result="within" if worst <= limit else "over", worst_byte_ratio=worst, planes=planes)


def output(*command):
    done = subprocess.run(command, check=True, capture_output=True, text=True, timeout=600)
    return done.stdout + done.stderr


def measure(movie, reference, size):
    """Payload and pooled per-plane PSNR against tightly packed 8-bit I420."""
    packets = json.loads(output("ffprobe", "-v", "error", "-select_streams", "v:0", "-of", "json",
                                "-show_entries", "packet=size", movie))["packets"]
    if reference.stat().st_size != len(packets) * size[0] * size[1] * 3 // 2:
        raise ValueError(f"{movie}: frame count or size differs from the reference")
    text = output("ffmpeg", "-nostdin", "-v", "info", "-xerror", "-i", movie, "-f", "rawvideo", "-pix_fmt", "yuv420p",
                  "-s", f"{size[0]}x{size[1]}", "-i", reference, "-lavfi",
                  # Pair pictures by index, the time bases differ. Untagged raw video
                  # next to a tagged movie would otherwise get a range conversion.
                  ";".join(f"[{i}:v]settb=1/1000,setpts=N*1000,setparams=range=tv:colorspace=bt709[{o}]"
                           for i, o in enumerate("ab")) + ";[a][b]psnr", "-f", "null", "-")
    m = re.search(r"PSNR y:(\S+) u:(\S+) v:(\S+) average:\S+ min:(\S+)", text)
    if not m or not all(math.isfinite(float(v)) for v in m.groups()):
        raise ValueError(f"{movie}: no finite PSNR")
    return dict(bytes=sum(int(p["size"]) for p in packets), frames=len(packets),
                psnr=dict(zip(PLANES, map(float, m.groups()))), worst_frame_db=float(m[4]))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("reference", type=Path, help="tightly packed 8-bit I420 both encoders were given")
    parser.add_argument("size", type=lambda v: tuple(map(int, v.split("x"))))
    parser.add_argument("fps", type=float)
    parser.add_argument("kbps", type=int, help="bitrate requested from the hardware encoder")
    parser.add_argument("movie", type=Path, help="hardware movie")
    parser.add_argument("software", nargs="+", help="MOVIE=ENCODER_US for at least four software qualities")
    args = parser.parse_args()
    if len(args.software) < 4:
        parser.error("need at least four software points")
    point = measure(args.movie, args.reference, args.size)
    qps = slice_qps(output("ffmpeg", "-nostdin", "-hide_banner", "-i", args.movie, "-map", "0:v:0", "-c", "copy",
                           "-bsf:v", "trace_headers", "-f", "null", "-"))
    if len(qps) != point["frames"]:
        raise ValueError("could not read one QP per picture")
    ladder = []
    for item in args.software:
        movie, us = item.rsplit("=", 1)
        ladder.append(measure(Path(movie), args.reference, args.size) | dict(us=int(us)))
    print(json.dumps(dict(
        hardware=point, qp_range=[min(qps), max(qps)],
        rate_exhausted=rate_exhausted(qps, point["bytes"], args.fps, args.kbps),
        software=ladder, **verdict(point, ladder)), indent=1))


if __name__ == "__main__":
    main()
