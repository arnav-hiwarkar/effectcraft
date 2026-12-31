"""Prepare verified inputs for software-bd --hw-table. Never installs a table."""
import argparse
import json
from pathlib import Path
import re
from statistics import median

from hardware_rd import ORDER, read_capture, screen
from run import digest


def pinned(path, expected):
    if digest(path) != expected:
        raise ValueError(f"changed evidence: {path}")


def timings(rows, arm):
    # The builder takes five real wall times. Select the faster control and
    # slower device run from each ABBA block, never the most favourable pair.
    choose = min if arm == "base" else max
    us = [row["run"]["wall_us"] for row in rows if row["arm"] == arm]
    if len(us) != 10:
        raise ValueError("incomplete ABBA blocks")
    return [choose(us[i:i+2]) for i in range(0, 10, 2)]


def prepare(directory, head, manifest, api, cases):
    rows = []
    originals = {}
    for scene, case in cases.items():
        reference, points = _scene(directory, head, manifest, api, scene, case)
        # Independent timings give identical pictures different capture hashes.
        # Count each original only once, using the digest checked by read_capture.
        if reference in originals:
            raise ValueError(f"{scene} repeats the original frames of {originals[reference]}")
        originals[reference] = scene
        rows.extend(points)
    return rows


def _scene(directory, head, manifest, api, scene, case):
    if not re.fullmatch("[a-z0-9]+", scene):
        raise ValueError("invalid scene")
    root = directory / scene
    receipt = root / "scores.jsonl"
    reference = root / "planes/original.i420"
    capture = root / "capture"
    pinned(receipt, case["scores_sha256"])
    pinned(capture / "capture.jsonl", case["capture_sha256"])
    pinned(root / "verification.json", case["verification_sha256"])
    verification = json.loads((root / "verification.json").read_text())
    checks = ("patched_software", "original_common_input", "colour", "timestamps", "seek",
              "drain", "device_readback", "same_build")
    if (any(verification[k] is not True for k in checks) or verification["head"] != head
            or verification["capture_sha256"] != case["capture_sha256"]
            or verification["scores_sha256"] != case["scores_sha256"]):
        raise ValueError("incomplete or unrelated operator verification")
    args, records, samples = read_capture(capture, reference)
    adapters = {"VideoToolbox": "vt-probe", "nvenc": "nvenc-probe", "qsv": "qsv-probe",
                "vaapi": "vaapi-probe", "amf": "amf-probe"}
    if args.adapter != adapters[api]:
        raise ValueError("different hardware API")
    scores = [json.loads(line) for line in receipt.read_bytes().splitlines()]
    header, end = scores[0], scores[-1]
    if (header["capture_sha256"] != case["capture_sha256"] or end["complete"] is not True
            or end["hold"] != [] or scores[1:len(records)-1] != records[1:-1]):
        raise ValueError("unmatched, held or incomplete quality receipt")
    codec = {"h264": "h264-high", "hevc": "hevc-main"}[args.codec]
    profile = {"h264": "High", "hevc": "Main"}[args.codec]
    paired = False
    output = []
    for i, (sample, result) in enumerate(zip(samples, scores[len(records)-1:-2], strict=True)):
        arm, target, _, wall = sample
        if (result["arm"], result["target"], result["median_wall_us"]) != (arm, target, wall):
            raise ValueError("score belongs to a different capture point")
        if result["stream"]["profile"] != profile:
            raise ValueError("unsupported codec profile")
        decoded = root / f"planes/{target}-{arm}.i420"
        pinned(decoded, result["decoded_sha256"])
        start = 1 + (i // 2) * len(ORDER)
        block = records[start:start + len(ORDER)]
        times = timings(block, arm)
        if arm == "base":
            route, key = "patched-software", "-"
            control = result, median(times)
        else:
            route = "hardware"
            keys = {r["run"]["calibration_key"] for r in block if r["arm"] == arm}
            key = block[1]["run"]["probe"].get("pair_key")
            if type(key) is not int or not 0 <= key < 2**64 or keys != {f"{key:016x}"}:
                raise ValueError("missing or inconsistent device key")
            key = f"{key:016x}"
            # Keep losing points in the fitted curves. Only this target
            # may carry a passing screen into the cross-scene intersection.
            if api == "VideoToolbox" and screen(*control, result, median(times))["candidate"]:
                route = "vt-screened"
                paired = True
        fields = [head, manifest, codec, scene, case["capture_sha256"], route, "verified", target,
                  result["video_bytes"], *args.size, args.frames, "original", reference, decoded, key, *times]
        if any(any(c in str(value) for c in "\t\r\n") for value in fields):
            raise ValueError("unexpected separator in table row")
        output.append("\t".join(map(str, fields)))
    if api == "VideoToolbox" and not paired:
        raise ValueError(f"{scene} has no same-target point meeting the hardware screen")
    return args.sha256["reference"], output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("rows", type=Path)
    args = parser.parse_args()
    manifest = digest(args.manifest)
    data = json.loads(args.manifest.read_text())
    if not re.fullmatch("[0-9a-f]{40}", data["head"]) or not data["scenes"]:
        parser.error("expected exact build head and scene evidence")
    rows = prepare(args.manifest.resolve().parent, data["head"], manifest, data["api"], data["scenes"])
    pinned(args.manifest, manifest)
    with args.rows.open("x") as output:
        print(*rows, sep="\n", file=output)
    print("Experiment manifest SHA-256", manifest)


if __name__ == "__main__":
    main()
