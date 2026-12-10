#!/usr/bin/env python3
"""Fork-only cell M10: first-click offsets in samples, per run, variant and decoder.

Usage: analyse.py <m10 dir> <out dir>
Reads run*/expected.json, run*/avf-stats.json, m10/test-exit.txt and run*/<variant>.<decoder>.f32
(interleaved stereo float32, 48 kHz, on the movie timeline: AVFoundation output is placed by
presentation time, ffmpeg output is shifted by its stream start time). Writes
<out>/m10-result.json and <out>/m10-result.md.

Offset = decoded peak frame - source frame of the click; 0 means the decoder plays the click
on its source sample. Exits 1 unless the verdict is positive:
  - every run has every variant x decoder decode with each click heard (peak >= MIN_CLICK) and
    known timing, and the Linux test passed in that run;
  - with the roll group, ffmpeg and both AVFoundation outputs hear every click at offset 0;
  - the runs' exports are byte-identical and give the same offsets.
`roll_changes_avf` (informational) says whether AVFoundation without the group was off.
All numbers are M (measured in this job).
"""
import array
import hashlib
import json
import math
import os
import sys
from pathlib import Path

REACH = 2_400
# The source clicks are 0.9; a decoded click below this is treated as not heard.
MIN_CLICK = 0.2
VARIANTS = ("noroll", "roll")
DECODERS = ("ffmpeg", "avf-track", "avf-mix")


def load(path, shift):
    a = array.array("f")
    a.frombytes(path.read_bytes())
    if sys.byteorder != "little":
        a.byteswap()
    if shift > 0:
        a = array.array("f", [0.0] * (2 * shift)) + a
    elif shift < 0:
        a = a[-2 * shift:]
    return a


def peak(stereo, around):
    """Frame of the loudest left sample near `around`, or None when no click is there."""
    frames = len(stereo) // 2
    window = range(max(0, around - REACH), min(frames, around + REACH))
    if not window:
        return None
    best = max(window, key=lambda i: abs(stereo[2 * i]))
    level = abs(stereo[2 * best])
    return best if math.isfinite(level) and level >= MIN_CLICK else None


def test_exits(root):
    f = root / "test-exit.txt"
    return dict(line.split() for line in f.read_text().split("\n") if line.strip()) if f.exists() else {}


def main():
    root, out = Path(sys.argv[1]), Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    runs = sorted(p for p in root.iterdir() if p.is_dir() and p.name.startswith("run"))
    exits = test_exits(root)
    result = {"cell": "M10", "label": "M", "metric": "first-click offset in samples (decoded peak - source frame)",
              "sha": os.environ.get("M10_SHA", ""), "base_sha": os.environ.get("M10_BASE_SHA", ""),
              "linux": (root / "linux-versions.txt").read_text() if (root / "linux-versions.txt").exists() else "",
              "macos": os.environ.get("M10_MACOS", ""), "test_exits": exits, "runs": {}}
    for run in runs:
        exp = json.loads((run / "expected.json").read_text())
        stats = json.loads((run / "avf-stats.json").read_text()) if (run / "avf-stats.json").exists() else {}
        r = {"expected": exp, "export_sha256": hashlib.sha256((run / "clicks.mp4").read_bytes()).hexdigest(),
             "avf_stats": stats, "offsets": {}}
        for v in VARIANTS:
            for d in DECODERS:
                f = run / f"{v}.{d}.f32"
                if not f.exists():
                    r["offsets"][f"{v}/{d}"] = None
                    continue
                shift = exp.get("ffmpeg_start_frames", {}).get(v) if d == "ffmpeg" else 0
                if shift is None:
                    r["offsets"][f"{v}/{d}"] = None
                    continue
                pcm = load(f, shift)
                peaks = [peak(pcm, c) for c in exp["clicks"]]
                r["offsets"][f"{v}/{d}"] = None if None in peaks else [p - c for p, c in zip(peaks, exp["clicks"])]
        result["runs"][run.name] = r

    names = list(result["runs"])
    zero = lambda n: [0] * len(result["runs"][n]["expected"]["clicks"])
    offs = lambda n, key: result["runs"][n]["offsets"].get(key)
    complete = len(names) >= 2 and all(offs(n, f"{v}/{d}") is not None for n in names for v in VARIANTS for d in DECODERS)
    tests_ok = len(names) >= 2 and all(exits.get(n) == "0" for n in names)
    same_bytes = len(names) >= 2 and len({result["runs"][n]["export_sha256"] for n in names}) == 1
    same_offsets = len({json.dumps(result["runs"][n]["offsets"], sort_keys=True) for n in names}) == 1
    roll_on_source = complete and all(offs(n, f"roll/{d}") == zero(n) for n in names for d in DECODERS)
    result["verdict"] = {
        "positive": bool(complete and tests_ok and roll_on_source and same_bytes and same_offsets),
        "complete": complete,
        "linux_tests_passed": tests_ok,
        "with_roll_all_decoders_on_source": roll_on_source,
        "without_roll_ffmpeg_on_source": complete and all(offs(n, "noroll/ffmpeg") == zero(n) for n in names),
        "without_roll_avf_on_source": complete and all(offs(n, f"noroll/{d}") == zero(n) for n in names for d in ("avf-track", "avf-mix")),
        "roll_changes_avf": complete and any(offs(n, f"noroll/{d}") != offs(n, f"roll/{d}") for n in names for d in ("avf-track", "avf-mix")),
        "runs_byte_identical": same_bytes,
        "runs_same_offsets": same_offsets,
    }
    (out / "m10-result.json").write_text(json.dumps(result, indent=1) + "\n")

    lines = ["# M10 AAC priming: first-click offset (M, samples at 48 kHz; 0 = on the source sample)", "",
             f"Head `{result['sha']}` · base `{result['base_sha']}` · macOS `{result['macos']}` · Linux tests {exits}", "",
             "| run | variant | ffmpeg | AVF track | AVF mix |", "|---|---|---|---|---|"]
    for n in names:
        for v in VARIANTS:
            lines.append(f"| {n} | {v} | " + " | ".join(str(offs(n, f"{v}/{d}")) for d in DECODERS) + " |")
    lines += ["", "Verdict: " + ", ".join(f"{k}={v}" for k, v in result["verdict"].items()), "",
              "Per run: edit media_time, export has roll, ffmpeg start frames, AVF buffer stats", ""]
    for n in names:
        e = result["runs"][n]["expected"]
        lines.append(f"- {n}: {e.get('edit_media_time')}, {e.get('export_has_roll')}, {e.get('ffmpeg_start_frames')}, "
                     f"{json.dumps(result['runs'][n]['avf_stats'])}")
    (out / "m10-result.md").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))
    sys.exit(0 if result["verdict"]["positive"] else 1)


if __name__ == "__main__":
    main()
