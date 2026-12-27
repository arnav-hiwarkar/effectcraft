"""Independent live reference check for software-bd. Generates its own I420 signal."""

import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile


BINARY = Path(__file__).resolve().parents[1] / "target/debug/software-bd"
RAW = ["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", "128x128", "-i"]
RGB = ("colorspace=iall=bt709:irange=tv:all=bt709:trc=iec61966-2-1:range=tv:format=yuv444p,"
       "scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24")


def check(directory, poses):
    def run(*args):
        return subprocess.check_output(args, cwd=directory, text=True)

    # Different errors on successive frames distinguish pooling SSE from averaging dB.
    original = bytearray()
    decoded = bytearray()
    errors = [[], [], []]
    for frame in poses:
        for plane, side in enumerate([128, 64, 64]):
            for y in range(side):
                for x in range(side):
                    sample = 48 + (x + 3 * y + 7 * frame) % 150 if plane == 0 else 128
                    delta = (frame + 1) * (plane + 2) * (1 if (x + y) % 3 else -1)
                    original.append(sample)
                    decoded.append(sample + delta)
                    errors[plane].append(delta * delta)
    expected = [10 * math.log10(255**2 / statistics.mean(e)) for e in errors]
    for name, data in [("ref", original), ("dist", decoded)]:
        (directory / name).write_bytes(data)
        # Here the generated signal itself is native I420 at 30 fps. In a real
        # experiment probe the original streams before any format conversion.
        receipt = run("ffprobe", "-v", "error", "-f", "rawvideo", "-pixel_format", "yuv420p",
                      "-video_size", "128x128", "-framerate", "30", "-select_streams", "v",
                      "-show_entries", "stream=width,height,pix_fmt,time_base,duration_ts:frame=width,height,pix_fmt,pts,duration,pkt_duration",
                      "-of", "compact=p=1:nk=0", name)
        (directory / f"{name}.ffprobe").write_text(receipt)
        run("ffmpeg", "-v", "error", *RAW, name, "-vf", RGB, f"{name}%d.png")

    # A separate libvmaf process with JSON pooled metrics, independent of the CSV reader.
    run("ffmpeg", "-v", "error", *RAW, "dist", *RAW, "ref", "-lavfi",
        "libvmaf=model=version=vmaf_v0.6.1:log_fmt=json:log_path=reference.json", "-f", "null", "-")
    expected.append(json.loads((directory / "reference.json").read_text())["pooled_metrics"]["vmaf"]["mean"])
    expected.append(statistics.mean(float(run("ssimulacra2", f"ref{i}.png", f"dist{i}.png")) for i in range(1, len(poses) + 1)))

    head, manifest = "a" * 40, "b" * 64
    row = [head, manifest, "moving", "c" * 64, "trial", "verified", "250", "1234", "128", "128", str(len(poses)), "ref", "dist"]

    def measure():
        return subprocess.run([BINARY, "--quality", "base", "trial", head, manifest],
                              cwd=directory, input="\t".join(row) + "\n", text=True, capture_output=True)

    result = measure()
    # This is a single measurement. An incomplete corpus must never pass.
    assert result.returncode == 1, result
    # The oracle above always processes every picture, including both holds.
    pairs = 1 + sum(a != b for a, b in zip(poses, poses[1:]))
    assert f"spatial PNG pairs scored {pairs}/{len(poses)}" in result.stdout, result
    actual = json.loads(result.stdout.split("SSIMULACRA2 ")[1].splitlines()[0])
    print("Independent Y U V VMAF SSIMULACRA2", expected)
    print("software-bd", actual)
    for value, oracle in zip(actual, expected, strict=True):
        assert abs(value - oracle) < 2e-6, (value, oracle)

    # Identical files and TSV, but conflicting native evidence. Check the
    # specific failure and absence of scores, not just an incomplete corpus.
    for name, old, new, reason in [
        ("ref", "width=128", "width=64", "native geometry"),
        ("dist", "yuv420p", "yuv420p10le", "native 8-bit"),
        ("ref", "time_base=1/30", "time_base=1/31", "presentation times differ"),
    ]:
        path = directory / f"{name}.ffprobe"
        original_receipt = path.read_text()
        assert old in original_receipt, original_receipt
        path.write_text(original_receipt.replace(old, new, 1))
        rejected = measure()
        assert rejected.returncode == 1 and reason in rejected.stderr, rejected
        assert "SSIMULACRA2" not in rejected.stdout, rejected
        path.write_text(original_receipt)
    (directory / "ref.ffprobe").unlink()
    missing = measure()
    assert missing.returncode == 1 and "cannot open native receipt" in missing.stderr, missing
    timed = row.copy()
    timed[4] = "aom-av1"
    timed.extend(["100"] * 5)
    screen = subprocess.run([BINARY, "--screen-control", "aom-av1-rt8-screen", head, manifest],
                            cwd=directory, input="\t".join(timed) + "\n", text=True, capture_output=True)
    assert screen.returncode == 1 and "cannot open native receipt" in screen.stderr, screen
    print("Rejected mismatched geometry, precision, timing and missing native receipt")


if __name__ == "__main__":
    for poses in ([0, 1, 2], [0] * 12 + [1] + [2] * 17):
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp), poses)
