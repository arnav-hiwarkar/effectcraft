"""Reconcile the five export-gate contrasts without multiplying speed ratios."""
import argparse
import json
import os
from pathlib import Path
import re
from statistics import geometric_mean, median

import paired_launches
from build_patched_cli import STACK

RELEASE = "2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd"


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def provenance(manifests, pairs, base, head, verify_codec):
    stock = manifests["stock"]
    arms = manifests["combined"]["arms"]
    require(base != head and all(re.fullmatch("[0-9a-f]{40}", s) for s in (base, head)), "invalid revisions")
    require(set(arms) == {"base", "head", "base-stack", "head-stack"}, "incomplete matrix")
    hashes = {row["sha256"] for row in arms.values()}
    require(len(hashes) == 4 and all(re.fullmatch("[0-9a-f]{64}", s) for s in hashes), "need four binaries")
    for side, rev in (("base", base), ("head", head)):
        plain, patched = arms[side], arms[side + "-stack"]
        require(plain == stock[side] and plain["revision"] == patched["revision"] == rev, "wrong comparison base or head")
        receipt = patched["receipt"]
        verify_codec(receipt, rev, plain["sha256"], patched["sha256"])
        require(receipt["attempt"] == stock["run"], "different build attempt")
        require(receipt["patches"] == [dict(name=p.name, sha256=d) for p, d in STACK], "changed patch stack")
    for name, (left, right) in pairs.items():
        manifest = manifests[name]
        require(manifest["arms"] == arms and manifest["base"] == arms[left] and manifest["head"] == arms[right],
                f"{name} swapped or substituted binaries")
        for key in ("run", "gate", "census", "generator"):
            require(manifest[key] == stock[key], f"{name} changed {key}")
    return stock["run"]


def direct(rows, attempt, scene):
    paired_launches.validate(rows, attempt, scene, 5)
    times = [p["base"]["ns"] / p["plain"]["ns"] for p in rows]
    tenfold = all(p["base"]["ns"] >= 10 * p["plain"]["ns"] for p in rows)
    return dict(median=median(times), slowest=min(times), tenfold_all_pairs=tenfold,
                base_first=median(times[::2]), head_first=median(times[1::2]))


def reconcile(root, gate, pairs, read, base, head):
    paths = {"stock": root, **{k: root / k for k in pairs}}
    manifests = {k: read(p / "manifest.json") for k, p in paths.items()}
    run = provenance(manifests, pairs, base, head, gate.verify_codec)
    held, results, recorded = {}, {}, {}
    attempts, decodes = {}, {}
    for name, path in paths.items():
        report = read(path / "gate.json")
        label = "base/head" if name == "stock" else " vs ".join(pairs[name])
        require(report["comparison"] == label and report["mode"] == "fresh-process CPU, disk cache off",
                f"{name} different experiment")
        require(not report["errors"] and set(report["scenes"]) == set(gate.FRAMES), f"{name} incomplete gate")
        require(report["status"] == ("HOLD" if report["held"] else "PASS"), f"{name} inconsistent verdict")
        require(set(report["held"]) <= set(gate.FRAMES), "unknown held scene")
        attempt = report.get("attempt")
        require(isinstance(attempt, str) and re.fullmatch("[0-9a-f]{32}", attempt)
                and attempt not in attempts.values(), f"{name} missing or repeated attempt")
        attempts[name] = attempt
        decodes[name] = {}
        recorded[name] = report["scenes"]
        for scene, issues in report["held"].items():
            held.setdefault(scene, {})[name] = issues
    for scene in gate.FRAMES:
        contrasts = {}
        witness = None
        for name, path in paths.items():
            data = read(path / f"{scene}.json")
            score, issues = gate.evaluate(scene, data)
            require(score == recorded[name][scene], f"{name}/{scene} score differs from gate report")
            if issues:
                held.setdefault(scene, {})[name] = issues
            # Only compare inputs used by this scene. The producer's working
            # directory also contains files left over from previous scenes.
            source = {scene + ".ecproj": data["sources"][scene + ".ecproj"]}
            asset = {"footage": "scene.mp4", "mattes": "photo.png"}.get(scene)
            if asset:
                source[asset] = data["sources"][asset]
            current = (data["plan"], source, data["checks"])
            if witness is None:
                witness = current
            elif witness != current:
                held.setdefault(scene, {})["cross_contrast"] = "changed plan, input or decoded output evidence"
            decodes[name][scene] = {receipt["decoded"] for receipt in data["checks"].values()}
            contrasts[name] = direct(data["rows"], attempts[name], scene)
        if contrasts["combined"]["median"] < 1 / 1.05:
            held.setdefault(scene, {})["combined_regression"] = "over 5% slower"
        if scene not in held:
            results[scene] = dict(regime=gate.REGIMES[scene], direct=contrasts)
    # A forged PASS can agree with every timing score. Recompute picture
    # relations separately for each contrast from the validated receipts.
    for name in paths:
        _, failures = gate.picture_costs(recorded[name], {}, decodes[name])
        for scene, issues in failures.items():
            held.setdefault(scene, {}).setdefault(name, issues)
            results.pop(scene, None)
    result = dict(run=run, base=base, head=head, release_base=base == RELEASE,
                  status="HOLD" if held else "PASS", held=held, scenes=results)
    if not held:
        combined = {scene: row["direct"]["combined"] for scene, row in results.items()}
        result.update(combined_geomean=geometric_mean(row["median"] for row in combined.values()),
                      worst=min(combined, key=lambda s: combined[s]["median"]),
                      tenfold_every_scene_and_pair=all(r["tenfold_all_pairs"] for r in combined.values()))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("head")
    parser.add_argument("--base", default=RELEASE)
    args = parser.parse_args()
    # Same pinned census and generator imports as codec_matrix.py.
    os.environ.setdefault("BENCH", str(Path("dist").resolve()))
    import ci_gate
    from codec_matrix import PAIRS
    from corpus_report import read

    result = reconcile(args.report, ci_gate, PAIRS, read, args.base, args.head)
    print(json.dumps(result, allow_nan=False))
    return int(result["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
