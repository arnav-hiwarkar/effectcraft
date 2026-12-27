"""Untimed same-setting HEVC screen. The shared RGB8 reference is a proxy."""
import math
import subprocess


class QualityFailure(ValueError):
    """A decoder, seek, audio or matched quality failure."""


def losses(stock, candidate):
    """PSNR(stock) - PSNR(candidate) on the same number of samples."""
    def delta(a, b):
        if a == b:
            return 0.0
        if not a:
            return "lost lossless"
        if not b:
            return "lossless"
        return 10 * math.log10(b / a)

    if len(stock) != len(candidate) or not stock:
        raise ValueError("inconsistent quality frame counts")
    pooled = delta(sum(stock), sum(candidate))
    frames = [delta(a, b) for a, b in zip(stock, candidate)]
    worst = "lost lossless" if "lost lossless" in frames else max(
        (v for v in frames if v != "lossless"), default="lossless")

    def exceeds(loss, limit):
        return loss == "lost lossless" or (loss != "lossless" and loss > limit)

    return dict(pooled_db=pooled, worst_frame_db=worst,
                failed=exceeds(pooled, 0.10) or exceeds(worst, 0.50))


def raw(plan, path, *options):
    subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-xerror", *options,
                    "-map", "0:v:0", "-fps_mode", "passthrough", "-threads:v", "1",
                    "-pix_fmt", "yuv420p10le", "-f", "rawvideo", path], check=True, timeout=900)
    if path.stat().st_size != plan["width"] * plan["height"] * 3 * plan["frames"]:
        raise QualityFailure("incomplete Main10 quality decode")


def measure(census, plan, work, outputs, checks):
    """One reference and at most one decoded raw movie on disk at a time."""
    import numpy as np
    from movie_gate import probe

    evidence = {}
    for key, movie in outputs.items():
        packets = probe(movie, "-select_streams", "v:0", "-show_packets",
                        "-show_entries", "packet=size")["packets"]
        if len(packets) != plan["frames"] or any(int(p["size"]) <= 0 for p in packets):
            raise QualityFailure("invalid video payload sizes")
        evidence[key] = dict(video_bytes=sum(int(p["size"]) for p in packets))
    if len({v["decoded"] for v in checks.values()}) == 1:
        return dict(outputs=evidence, reference="identical independent decode")

    # Use the stock release to render one common reference. Never compare
    # a candidate to its own rendering. Preserve the full odd RGB image
    # until cropping the right and bottom edges for the 4:2:0 movie.
    png = dict(plan, fmt="png", opts=["--channels", "rgb", "--audio", "off"], audio=False)
    reference = census.export(png, work, "base")
    width, height = plan["width"], plan["height"]
    target = work / "reference.yuv"
    raw(plan, target, "-framerate", plan["fps"], "-i", work / "base/f_%05d.png",
        "-vf", f"crop={width}:{height}:0:0,scale=in_range=full:out_range=tv:out_color_matrix=bt709:flags=area")
    pixels = width * height
    for key, movie in outputs.items():
        decoded = work / "decoded.yuv"
        raw(plan, decoded, "-i", movie)
        errors = {plane: [] for plane in "YUV"}
        with decoded.open("rb") as actual, target.open("rb") as expected:
            for _ in range(plan["frames"]):
                for plane, count in zip("YUV", (pixels, pixels // 4, pixels // 4)):
                    a = np.fromfile(actual, dtype="<u2", count=count)
                    b = np.fromfile(expected, dtype="<u2", count=count)
                    if len(a) != count or len(b) != count or max(a.max(), b.max()) > 1023:
                        raise QualityFailure("invalid Main10 plane")
                    diff = a.astype(np.int32) - b
                    errors[plane].append(int(np.sum(diff * diff, dtype=np.int64)))
        decoded.unlink()
        evidence[key]["sse"] = errors
    return dict(outputs=evidence, reference="stock release RGB8 to limited BT.709 Main10",
                png_sha256=reference["digest"], yuv_sha256=census.sha(target))


def compare(evidence, checks, left, right):
    a, b = checks[left], checks[right]
    before, after = (evidence["outputs"][k] for k in (left, right))
    issues = []
    if a.get("pcm_sha256") != b.get("pcm_sha256"):
        issues.append("changed decoded audio")
    if after["video_bytes"] * 100 > before["video_bytes"] * 105:
        issues.append("video payload increase over 5%")
    planes = {}
    if a["decoded"] != b["decoded"]:
        for plane in "YUV":
            planes[plane] = losses(before["sse"][plane], after["sse"][plane])
            if planes[plane]["failed"]:
                issues.append(f"{plane} PSNR outside pooled or worst-frame budget")
    return dict(issues=issues, loss=planes, payload_ratio=after["video_bytes"] / before["video_bytes"])
