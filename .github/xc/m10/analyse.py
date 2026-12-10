#!/usr/bin/env python3
"""Fork-only cell M10: first-click offsets in samples, per run, variant and decoder.

Usage: analyse.py <m10 dir> <out dir>
Reads run*/expected.json and run*/<variant>.<decoder>.f32 (interleaved stereo float32, 48 kHz),
writes <out>/m10-result.json and <out>/m10-result.md. Exits 1 unless the verdict is positive:
with the roll group, AVFoundation (track and mix output) hears every click on the same sample as
the ffmpeg oracle, in both runs, and the two runs' exports are byte-identical.
All numbers are M (measured in this job).
"""
import array
import hashlib
import json
import os
import sys
from pathlib import Path

REACH = 2_400
VARIANTS = ("noroll", "roll")
DECODERS = ("ffmpeg", "avf-track", "avf-mix")


def load(path):
    a = array.array("f")
    a.frombytes(path.read_bytes())
    if sys.byteorder != "little":
        a.byteswap()
    return a


def peak(stereo, around):
    frames = len(stereo) // 2
    window = range(max(0, around - REACH), min(frames, around + REACH))
    return max(window, key=lambda i: abs(stereo[2 * i]))


def main():
    root, out = Path(sys.argv[1]), Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    runs = sorted(p for p in root.iterdir() if p.is_dir() and p.name.startswith("run"))
    result = {"cell": "M10", "label": "M", "metric": "first-click offset in samples (decoded peak - source sample)",
              "sha": os.environ.get("M10_SHA", ""), "base_sha": os.environ.get("M10_BASE_SHA", ""),
              "linux": (root / "linux-versions.txt").read_text() if (root / "linux-versions.txt").exists() else "",
              "macos": os.environ.get("M10_MACOS", ""), "runs": {}}
    for run in runs:
        exp = json.loads((run / "expected.json").read_text())
        r = {"expected": exp, "export_sha256": hashlib.sha256((run / "clicks.mp4").read_bytes()).hexdigest(), "offsets": {},
             "first_pts": json.loads((run / "avf-first-pts.json").read_text()) if (run / "avf-first-pts.json").exists() else {}}
        for v in VARIANTS:
            for d in DECODERS:
                f = run / f"{v}.{d}.f32"
                if not f.exists():
                    r["offsets"][f"{v}/{d}"] = None
                    continue
                pcm = load(f)
                r["offsets"][f"{v}/{d}"] = {"offsets": [peak(pcm, c) - c for c in exp["clicks"]], "frames": len(pcm) // 2}
        result["runs"][run.name] = r

    def offs(run, key):
        o = result["runs"][run]["offsets"].get(key)
        return o and o["offsets"]

    names = list(result["runs"])
    same_bytes = len({result["runs"][n]["export_sha256"] for n in names}) == 1 and len(names) >= 2
    same_offsets = len({json.dumps(result["runs"][n]["offsets"], sort_keys=True) for n in names}) == 1
    roll_ok = all(offs(n, "roll/ffmpeg") is not None and offs(n, f"roll/{d}") == offs(n, "roll/ffmpeg") for n in names for d in ("avf-track", "avf-mix"))
    noroll_equal = all(offs(n, f"noroll/{d}") == offs(n, "noroll/ffmpeg") for n in names for d in ("avf-track", "avf-mix"))
    oracle_on_source = all(offs(n, f"{v}/ffmpeg") == [0] * len(result["runs"][n]["expected"]["clicks"]) for n in names for v in VARIANTS)
    result["verdict"] = {
        "positive": bool(roll_ok and same_bytes and same_offsets),
        "with_roll_avf_equals_oracle": roll_ok,
        "without_roll_avf_equals_oracle": noroll_equal,
        "oracle_on_source_sample": oracle_on_source,
        "runs_byte_identical": same_bytes,
        "runs_same_offsets": same_offsets,
    }
    (out / "m10-result.json").write_text(json.dumps(result, indent=1) + "\n")

    lines = [f"# M10 AAC priming: first-click offset (M, samples at 48 kHz)", "",
             f"Head `{result['sha']}` · base `{result['base_sha']}` · macOS `{result['macos']}`", "",
             "| run | variant | ffmpeg | AVF track | AVF mix |", "|---|---|---|---|---|"]
    for n in names:
        for v in VARIANTS:
            row = [str(offs(n, f"{v}/{d}")) for d in DECODERS]
            lines.append(f"| {n} | {v} | " + " | ".join(row) + " |")
    lines += ["", "Verdict: " + ", ".join(f"{k}={v}" for k, v in result["verdict"].items()), "",
              "Edit media_time / export has roll: " + ", ".join(
                  f"{n}: {result['runs'][n]['expected'].get('edit_media_time')} / {result['runs'][n]['expected'].get('export_has_roll')}" for n in names)]
    (out / "m10-result.md").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))
    sys.exit(0 if result["verdict"]["positive"] else 1)


if __name__ == "__main__":
    main()
