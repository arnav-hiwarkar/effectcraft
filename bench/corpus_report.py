"""Read original, unpacked fork artifacts offline, preserving JSON key order.

    python3 bench/corpus_report.py census path/to/measurements-1
    python3 bench/corpus_report.py repeat path/containing/rows-shards

Use one directory per run and keep shard files separate. Wall ns and peak RSS
KiB are whole-export medians. Ratios above one favor the candidate. The edit
control is full, the footage-only audio control is quiet, all others use base.
Held scenes count toward every applicable aggregate. Exit 2 suppresses corpus
scores for missing or invalid evidence. Exit 1 means diagnostic HOLD even with
complete measurements. Neither producer supplies all six correctness gates.
"""
import argparse
import json
import math
import re
from pathlib import Path

from corpus import FRAMES, aggregate, comparison, expected_plan

# Attempt 1 only. Census binary digests come from the build sidecars, repeat
# digests from rows-demo. The repeat workflow pins the commits, not the row JSON.
INTEGRATION = "a6887eef57bf3ebf9c840338127b05c949f967e0"
HARNESS = "486c019cdd8cf24e9835091876913c64e688c9b6"
CENSUS = dict(
    run="51950120723.1", GITHUB_SHA="dd04a18019b75fea099bdf1ac90ba89c8a2138f3",
    BASE="394954b1812fbcb63c06ed9d2153716b1a4284bc", HEAD_REV=INTEGRATION,
    PATCH="87dacba88e7f07c35005985f0459eb9e84a2dd470bd5890ad49f4f4f7376150c",
    LIB_REV="a754ce614e68eaa6f767c8ede383085666f89264", HARNESS=HARNESS,
    binaries=dict(base="eeef5190de9dccafc12bedd0a184153d1dfa669852789db2ab35fe8b9b2b1595",
                  head="de307aaaff8467194d77eaffe1098cd124f8ea60315b3590a0a36e8eb8f2140b"))
REPEAT = dict(
    run="51949790830.1", GITHUB_SHA=HARNESS, BASE=INTEGRATION,
    HEAD_REV="6e7cde2c5a16e20d035e9a38a937b06132a5eab5",
    binaries=dict(base="15614ce4572e17dff2e299f1abbfb7b6f8864edf19dbadb6628715fcde818188",
                  head="b2f1b501e37bf902d71cc4139172f5f09002675f5010ef233d167f25f7df70cd"))
GAPS = {
    "G1": "No independent encoder reconstruction captures",
    "G2": "No matched-quality rate ladders or worst-frame budget",
    "G3": "No independent container and bitstream signalling comparison",
    "G4": "No full geometry, precision and alpha charts",
    "G5": "No cancel, overwrite, crash and disk-full fault injection",
    "G6": "No expanded adverse-condition corpus",
}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def unique(items):
    result = {}
    for key, value in items:
        require(key not in result, f"duplicate key {key}")
        result[key] = value
    return result


def read(path):
    data = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique)
    json.dumps(data, allow_nan=False)
    return data


def digest(value):
    require(re.fullmatch("[0-9a-f]{64}", value), "invalid SHA-256")
    return value


def integer(value, name, low=0, high=2**63-1):
    require(type(value) is int and low <= value <= high, f"invalid {name}")
    return value


def messages(values):
    require(isinstance(values, list) and all(isinstance(v, str) and v for v in values),
            "invalid issue list")
    return values


def census_identity(path):
    require(read(path) == CENSUS, "wrong manifest")
    for side, rev in (("base", "BASE"), ("head", "HEAD_REV")):
        for suffix, expected in (("rev", CENSUS[rev]), ("run", CENSUS["run"]),
                                 ("sha256", f"{CENSUS['binaries'][side]}  dist/{side}")):
            name = f"{side}.{suffix}"
            require((path.parent / name).read_text().strip() == expected, f"wrong {name}")


def census_rows(scene, data, issues):
    issues.extend(messages(data["issues"]))
    sources = data["sources"]
    digest(sources[scene + ".ecproj"])
    if scene in ("footage", "mattes"):
        digest(sources["scene.mp4" if scene == "footage" else "photo.png"])
    rows = data["rows"]
    outputs = {r["digest"] for pair in rows for r in pair.values()}
    require(data["checks"].keys() == outputs, "missing or extra decode receipts")
    if len(outputs) != 1:
        issues.append("different file bytes")
    for receipt in data["checks"].values():
        require("error" not in receipt, f"decode failed: {receipt.get('error')}")
        digest(receipt["decoded"])
        if scene == "footage":
            digest(receipt["pcm_sha256"])
        if scene == "alpha":
            low, high = receipt["alpha_range"]
            integer(low, "alpha minimum", 0, 0)
            integer(high, "partial alpha", 1, 254)
        if scene == "deep":
            integer(receipt["first_frame_luma_levels"], "luma levels", 1, 1024)
    return rows


def repeat_rows(scene, data, issues):
    plan = data["plan"]
    require(plan["run"] == [*REPEAT["run"].split("."), HARNESS] and
            plan["binary"] == [REPEAT["binaries"][s] for s in ("base", "head")],
            "wrong run or binaries")
    require(digest(plan["seed"]) != digest(plan["revision"]), "unchanged project")
    rows = []
    require(isinstance(data["pairs"], list), "invalid pair list")
    for i, pair in enumerate(data["pairs"], 1):
        require(pair["scene"] == scene and integer(pair["rep"], "rep") == i, f"wrong pair {i}")
        issues.extend(f"pair {i}: {e}" for e in messages(pair["errors"]))
        changed = integer(pair["different_frames"], "different_frames", 0, FRAMES[scene])
        if changed:
            issues.append(f"pair {i}: {changed} decoded frames differ from fresh")
        if "psnr_vs_fresh" in pair:
            require(changed and len(messages(pair["psnr_vs_fresh"])) == FRAMES[scene],
                    f"pair {i}: inconsistent revision evidence")
        rows.append(pair["rows"])
    return rows


def score_scene(scene, data, repeat, issues):
    expected = expected_plan(scene)
    n = FRAMES[scene]
    controls, cached = ["base", "plain"], []
    modes = {"plain": "base"}
    if repeat:
        interval = min(30, n // 3)
        expected["edit"] = [interval - 2, interval + min(12, n // 6)]
        controls.insert(1, "full")
        cached = ["cold", "again", "edit"]
        modes.update(cold="base", again="base", edit="full")
        if scene == "footage":
            controls.append("quiet")
            cached.append("audio")
            modes["audio"] = "quiet"
    plan = data["plan"]
    require(all(json.dumps(plan[k]) == json.dumps(v) for k, v in expected.items()), "wrong plan")
    rows = (repeat_rows if repeat else census_rows)(scene, data, issues)
    require(isinstance(rows, list) and len(rows) == 5, "expected five pairs")
    seen, outputs = set(), {}
    for i, pair in enumerate(rows, 1):
        # Both producers serialize in execution order. Census has no explicit rep id.
        order = controls + cached if i % 2 else cached + controls[::-1]
        require(list(pair) == order, f"pair {i}: wrong sides or order")
        for label, row in pair.items():
            for key in ("ns", "kib", "bytes"):
                integer(row[key], f"{i}/{label}/{key}", 1)
            signature = (label, row["ns"], row["kib"], digest(row["digest"]))
            require(signature not in seen, f"pair {i}/{label}: duplicated measurement")
            seen.add(signature)
            outputs.setdefault(label, set()).add((row["digest"], row["bytes"]))
            timing = row["timing"]
            integer(timing["frames"], "frame count", n, n)
            if integer(timing.get("gpu_fallback_frames", 0), "fallback", 0, n):
                issues.append(f"pair {i}/{label}: GPU fallback")
            reuse = integer(timing.get("reused_frames", 0), "reuse", 0, n)
            if ((label in ("again", "audio") and reuse != n) or
                    (label == "edit" and reuse == n) or (label in controls + ["cold"] and reuse)):
                issues.append(f"pair {i}/{label}: unexpected reuse {reuse}/{n}")
            if integer(row["cache"], "cache bytes") and not repeat:
                issues.append(f"pair {i}/{label}: unexpected cache")
            if label in ("plain", "cold", "again") and any(
                    row[key] != pair["base"][key] for key in ("digest", "bytes")):
                issues.append(f"pair {i}/{label}: output differs from base")
            if label in ("edit", "full", "audio", "quiet") and row["digest"] == pair["base"]["digest"]:
                issues.append(f"pair {i}/{label}: edit produced unchanged bytes")
    for label, variants in outputs.items():
        if len(variants) > 1:
            issues.append(f"{label}: output varies between trials")
    scores = {}
    for head, base in modes.items():
        scores[head] = comparison(rows, base, head, paired=repeat)
        for metric, values in scores[head].items():
            if values["ratio"] < 1:
                issues.append(f"{head}/{metric} regression")
    return scores


def finalized(summary, raw):
    # A census scene is saved before its last verification. Require finalization.
    require(summary["diagnostic_only"] is True and summary["scenes"] == raw and
            summary["held"] == [s for s in FRAMES if s in raw and raw[s]["issues"]],
            "unfinished or inconsistent census summary")
    for metric in ("ns", "kib"):
        saved, computed = summary[metric], aggregate(raw, metric)
        require(saved["worst"] == computed["worst"] and all(
            type(saved[k]) in (int, float) and math.isclose(saved[k], computed[k])
            for k in ("geomean", "worst_regression_pct")), f"inconsistent {metric} summary")


def report(root, repeat):
    scenes, held, errors = {}, {}, {}
    result = dict(diagnostic_only=True, status="HOLD", gates_held=GAPS,
                  expected_identity=REPEAT if repeat else CENSUS,
                  ratio="median of paired ratios" if repeat else "ratio of medians",
                  scenes=scenes, held=held, incomplete=errors)
    files, duplicates = {}, set()
    for path in root.rglob("*.json"):
        if path.stem in files:
            duplicates.add(path.stem)
        files[path.stem] = path
    for name in duplicates:
        errors[name + ".json"] = "duplicate artifact"
        del files[name]
    expected = set(FRAMES) if repeat else {*FRAMES, "manifest", "summary"}
    for name in files.keys() - expected:
        errors[name] = "unexpected artifact"
    invalid = (KeyError, TypeError, AttributeError, ValueError, OSError, RecursionError, OverflowError)
    if not repeat:
        try:
            census_identity(files["manifest"])
        except invalid as exc:
            errors["manifest"] = str(exc)
    raw, sources = {}, set()
    for scene in FRAMES:
        issues = []
        try:
            data = read(files[scene])
            scores = score_scene(scene, data, repeat, issues)
            source = data["plan"]["seed"] if repeat else data["sources"][scene + ".ecproj"]
            require(source not in sources, "duplicate scene source")
            sources.add(source)
            if not repeat:
                require("manifest" not in errors and files[scene].parent == files["manifest"].parent,
                        "unbound census scene")
                raw[scene] = dict(**scores["plain"], issues=data["issues"])
            scenes[scene] = scores
        except invalid as exc:
            errors[scene] = str(exc) if scene in files else "missing scene"
        if issues:
            held[scene] = issues
    if not repeat:
        try:
            require(files["summary"].parent == files["manifest"].parent, "unbound summary")
            finalized(read(files["summary"]), raw)
        except invalid as exc:
            errors["summary"] = str(exc)
    if not errors:
        result["all_scenes_including_held"] = {
            mode: {metric: aggregate({s: scores[mode] for s, scores in scenes.items()}, metric)
                   for metric in ("ns", "kib")}
            for mode in (("plain", "cold", "again", "edit") if repeat else ("plain",))
        }
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=("census", "repeat"))
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    output = report(args.directory, args.kind == "repeat")
    print(json.dumps(output, indent=2, allow_nan=False))
    raise SystemExit(2 if output["incomplete"] else 1)
