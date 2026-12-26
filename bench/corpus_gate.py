"""Measure an interleaved pair from a pinned manifest and summarize the complete matrix."""

import argparse
import hashlib
import json
import os
import re
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from movie_gate import VIDEO_KEYS, inspect_movie, rational, require


CLASSES = {"demo", "title", "cards", "moving", "grid", "footage", "fractal", "three",
           "mattes", "mblur", "moving4k", "cards4k", "alpha", "deep", "odd"}
SIDES = ("base", "head")
REPS = range(1, 6)


def unique(pairs):
    obj = {}
    for key, value in pairs:
        require(key not in obj, f"duplicate JSON key {key}")
        obj[key] = value
    return obj


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, allow_nan=False).encode()).hexdigest()


def file_hash(path):
    with Path(path).open("rb") as src:
        return hashlib.file_digest(src, "sha256").hexdigest()


def validate(plan):
    require(re.fullmatch(r"[1-9][0-9]*\.[1-9][0-9]*", plan["run"]), "CI run.attempt")
    for side in SIDES:
        require(re.fullmatch("[a-f0-9]{40}", plan[side]["commit"]), f"{side} commit")
        require(re.fullmatch("[a-f0-9]{64}", plan[side]["binary"]), f"{side} artifact")
    for field in ("commit", "binary"):
        require(plan["base"][field] != plan["head"][field], f"same {field}")
    scenes = plan["scenes"]
    require(CLASSES <= set(scenes), f"missing classes {sorted(CLASSES - set(scenes))}")
    sources = set()
    for name, scene in scenes.items():
        key = scene["source"]
        require(re.fullmatch("[a-f0-9]{64}", key) and key not in sources,
                f"missing or repeated source for {name}")
        sources.add(key)
        for side in SIDES:
            require(re.fullmatch("[a-f0-9]{64}", scene["recon"][side]),
                    f"{side} reconstruction digest")
        for field in ("frames", "width", "height", "source_width", "source_height"):
            require(type(scene[field]) is int and scene[field] > 0, f"{name} {field}")
        for field in (*VIDEO_KEYS, "format", "comp", "extension"):
            require(scene[field] not in (None, "", "unknown", "unspecified", "N/A"),
                    f"missing {name} {field}")
        require(re.fullmatch("[a-z0-9]+", scene["extension"]), "extension")
        require(isinstance(scene["options"], list) and all(
            isinstance(opt, str) and opt.split("=")[0] not in
            {"--out", "--project", "--format", "--comp", "--demo", "--empty"}
            for opt in scene["options"]), "option overrides plan")
        require(rational(scene["fps"]) > 0, "fps")
        require(isinstance(scene["media"], dict) and all(
            re.fullmatch("[a-f0-9]{64}", sha) for sha in scene["media"].values()), "media")
        audio = scene["audio"]
        if audio is not None:
            require(audio["codec_name"] and int(audio["sample_rate"]) > 0
                    and audio["channels"] > 0 and audio["samples"] > 0, "audio plan")
            rational(audio["start"])
    require(scenes["footage"]["media"] and scenes["footage"]["audio"], "footage with audio")
    for name in ("moving4k", "cards4k"):
        large = scenes[name]
        require(min(large["width"], large["height"]) >= 2160
                and max(large["width"], large["height"]) >= 3840, "4K dimensions")
    odd = scenes["odd"]
    require(odd["source_width"] % 2 or odd["source_height"] % 2, "odd source dimensions")
    require(scenes["alpha"]["pix_fmt"].startswith(("yuva", "rgba", "gbrap")), "missing alpha")
    require("10" in scenes["deep"]["pix_fmt"], "missing 10-bit")
    return digest(plan)


def measure(plan, scene_name, rep, source, base, head, recon):
    manifest = validate(plan)
    require(os.environ["GITHUB_RUN_ID"] + "." + os.environ["GITHUB_RUN_ATTEMPT"]
            == plan["run"], "wrong CI run")
    require(rep in REPS, "repetition")
    scene = plan["scenes"][scene_name]
    def verify_sources():
        require(file_hash(source) == scene["source"], "source differs from plan")
        for asset, expected in scene["media"].items():
            require(file_hash(source.parent / asset) == expected, "media differs from plan")

    verify_sources()
    binaries = {"base": base, "head": head}
    for side in SIDES:
        require(file_hash(binaries[side]) == plan[side]["binary"], "wrong binary")
    pair = {"scene": scene_name, "rep": rep, "manifest": manifest}
    with tempfile.TemporaryDirectory() as tmp:
        out = {}
        for side in SIDES if rep % 2 else reversed(SIDES):
            out[side] = Path(tmp) / (side + "." + scene["extension"])
            rss = Path(tmp) / (side + ".rss")
            start = time.monotonic_ns()
            subprocess.run([
                "/usr/bin/time", "-f", "%M", "-o", rss, binaries[side], "render",
                "--project", source, "--comp", scene["comp"], "--out", out[side],
                "--format", scene["format"], *scene["options"],
            ], check=True, stdout=subprocess.DEVNULL, timeout=1800)
            elapsed = time.monotonic_ns() - start
            pair[side] = {"ns": elapsed, "kib": int(rss.read_text())}

        # Decode only after both timed runs. Reference hashes must come from independent
        # reconstruction captures for the same source/settings, never from the decoder.
        for side in SIDES:
            sha = scene["recon"][side]
            _, audio = inspect_movie(out[side], scene, recon[side], sha)
            # Every decoded frame matched the corresponding raw bytes and their joint
            # hash. Use that raw hash directly so the summary can validate this binding.
            pair[side].update(file=file_hash(out[side]), video=sha, audio=digest(audio))
    verify_sources()
    return pair


def summarize(plan, rows):
    manifest = validate(plan)
    groups = {name: {} for name in plan["scenes"]}
    for row in rows:
        require(row["manifest"] == manifest, "mixed plan or run")
        name, rep = row["scene"], row["rep"]
        require(name in groups and type(rep) is int and rep in REPS
                and rep not in groups[name], f"unknown or duplicate {name} {rep}")
        for side in SIDES:
            for metric in ("ns", "kib"):
                value = row[side][metric]
                require(type(value) is int and 0 < value < 2**63, f"invalid {metric}")
            for field in ("file", "video", "audio"):
                require(re.fullmatch("[a-f0-9]{64}", row[side][field]), f"invalid {field}")
            scene = plan["scenes"][name]
            require(row[side]["video"] == scene["recon"][side], f"{name} wrong reconstruction")
            require((row[side]["audio"] == digest(None)) == (scene["audio"] is None),
                    f"{name} audio presence")
        require(row["base"]["audio"] == row["head"]["audio"], f"{name} audio changed")
        groups[name][rep] = row

    scores = {}
    for name, group in groups.items():
        require(set(group) == set(REPS), f"incomplete scene {name}")
        for side in SIDES:
            require(len({(row[side]["file"], row[side]["video"], row[side]["audio"])
                         for row in group.values()}) == 1,
                    f"non-deterministic {name} {side}")
        first = group[1]
        require(all(row["base"]["video"] == row["head"]["video"] for row in group.values()),
                f"{name} decoded pixels differ; CD quality evidence required")
        result = {"changed_bytes": first["base"]["file"] != first["head"]["file"]}
        for metric, ratio in (("ns", "speedup"), ("kib", "memory_reduction")):
            before, after = [statistics.median(row[s][metric] for row in group.values())
                             for s in SIDES]
            result[metric] = [before, after]
            result[ratio] = before / after
        scores[name] = result
    report = {"manifest": manifest, "scenes": scores}
    for metric in ("speedup", "memory_reduction"):
        worst = min(scores, key=lambda s: scores[s][metric])
        report[metric] = {
            "geomean": statistics.geometric_mean(item[metric] for item in scores.values()),
            "worst_scene": worst, "worst_ratio": scores[worst][metric],
            "worst_regression_pct": max(0, 100 * (1 / scores[worst][metric] - 1)),
        }
    return report


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("plan", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    paired = commands.add_parser("pair")
    paired.add_argument("scene")
    paired.add_argument("rep", type=int)
    for key in ("source", "base", "head", "base_recon", "head_recon"):
        paired.add_argument(key, type=Path)
    commands.add_parser("summary").add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    plan = json.loads(args.plan.read_text(), object_pairs_hook=unique)
    if args.command == "pair":
        report = measure(plan, args.scene, args.rep, args.source, args.base.resolve(),
                         args.head.resolve(), {"base": args.base_recon, "head": args.head_recon})
    else:
        report = summarize(plan, (json.loads(p.read_text(), object_pairs_hook=unique)
                                  for p in args.files))
    print(json.dumps(report, sort_keys=True, allow_nan=False))
    if args.command == "summary":
        require(report["speedup"]["worst_ratio"] >= 1, "at least one scene regressed")


if __name__ == "__main__":
    main()
