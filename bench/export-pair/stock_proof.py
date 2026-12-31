"""Audit reviewed opt-ins. Optionally screen fresh stock CPU exports on Darwin/Linux."""
import argparse
import json
from pathlib import Path
import platform
import re
from statistics import median
import subprocess
import sys
import tomllib

import compare
import run

ROOT = Path(__file__).resolve().parents[2]
REVIEWED = "90003cf56d82d0c96ac6cef0ac403e557e5002b7"
RELEASE = "2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd"
REPEAT = 5
THREADS = 4
PRODUCTION = ("crates/*/src/*.rs", "apps/*/src/*.rs", ":!*/tests/*", ":!*/tests.rs")

# Original 26 trials, including the shared admission switch and three
# non-environment controls, followed by newer preview, GPU and GOP trials.
TRIALS = {
    222: "EARLY_MATTE", 223: "CLASSIC_SHADOW_PREFIX", 235: "POINTWISE_RETRY",
    238: "NOISE_ROWS", 246: "STYLED_SHUTTER", 257: "ANIMATED_PANEL_COVER",
    264: "FUSE_BURN_DODGE", 255: "BOUND_PREROLL", 263: "PNG_ARENA_HEADROOM",
    226: "SPARSE_DISK_CARRY", 233: "TIMELINE_DISK_BATCH",
    224: "PREFETCH_ADMISSIONS", 236: "PREFETCH_ADMISSIONS",
    234: "PLAYBACK_QUEUE_RESERVE", 241: "PRUNE_HIDDEN_PANES",
    242: "waste_guard", 260: "payload_guard", 231: "GPU_UPLOAD_PLAN",
    232: "TIMEWARP_INTERN", 248: "GPU_CLASSIC_OVERLAP", 249: "GPU_LUT_STORE",
    259: "GPU_DIRECT_BLUR_MAP", 265: "GPU_EQUALIZE_INPUT", 237: "sealed-track",
    258: "ENCODER_SESSION_POOL", 261: "AUTO_REQUIRE_WORKLOAD",
    253: "SKIP_CANCELLED_PREVIEW_RENDERS", 303: "CANCEL_PREVIEW_PROBE",
    277: "GPU_AUTO_GRADE_INPUT", 288: "GPU_GRAIN_SOURCE", 268: "GOP_RAM",
}


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def guards(revision):
    # Compare complete reviewed lines, not just flag spellings. A negation,
    # extra read or changed fallback must send the switch back for review.
    names = {name for name in TRIALS.values() if name.isupper()}
    pattern = '"EFFECTCRAFT_(' + '|'.join(sorted(names)) + ')"'
    matches = git("grep", "-nE", pattern, revision, "--", *PRODUCTION)
    found = {}
    for match in matches.splitlines():
        _, path, number, line = match.split(":", 3)
        for name in re.findall(pattern, line):
            if name in found:
                raise ValueError(f"multiple reads of {name}")
            found[name] = (path, int(number), line.strip())
    if names - found.keys():
        raise ValueError(f"missing guards {names - found.keys()}")
    return found


def inventory(head):
    expected = guards(REVIEWED)
    current = guards(head)
    for name, (path, _, code) in current.items():
        old_path, _, old_code = expected[name]
        if (path, code) != (old_path, old_code):
            raise ValueError(f"review changed guard {name} in {path}")

    # The overlap option is interpreted in a different module.
    placement = "crates/gpu/src/placement.rs"
    source = git("show", f"{head}:{placement}")
    if not re.search(r'let on = Some\(OsStr::new\("1"\)\);\s+let classic_overlap = overlap == on;', source):
        raise ValueError("review GPU overlap default")

    spec = "crates/export/src/speculate.rs"
    source = git("show", f"{head}:{spec}")
    if "#[derive(Default)]\npub struct Speculator {" not in source:
        raise ValueError("review Speculator default")
    for field in ("waste_guard", "payload_guard"):
        number = source[:source.index(f"    {field}: bool,")].count("\n") + 1
        current[field] = (spec, number, "derived bool default")
    setters = git("grep", "-E", "set_(waste|payload)_guard", head, "--", *PRODUCTION)
    if any("pub fn set_" not in line for line in setters.splitlines()):
        raise ValueError("review guard setter use")

    manifest = "crates/export/Cargo.toml"
    source = git("show", f"{head}:{manifest}")
    features = tomllib.loads(source)["features"]
    if features.get("sealed-track") != [] or features.get("default"):
        raise ValueError("review export features")
    if len(git("grep", "sealed-track", head, "--", "*Cargo.toml").splitlines()) != 1:
        raise ValueError("review sealed-track feature use")
    current["sealed-track"] = (manifest, source[:source.index("sealed-track")].count("\n") + 1,
                               "excluded from default features")
    rows = []
    for pr, name in TRIALS.items():
        path, number, code = current[name]
        control = f"EFFECTCRAFT_{name}" if name.isupper() else name
        rows.append(dict(pr=pr, control=control, default=False, source=f"{path}:{number}", evidence=code))
    return rows


def unreviewed(head):
    """Switches production code gained since the release that no reviewed trial covers."""
    pattern = r"""var(_os)?\("EFFECTCRAFT_[A-Z0-9_]+"\)"""
    head_names, release_names = (
        set(re.findall("EFFECTCRAFT_[A-Z0-9_]+", git("grep", "-hoE", pattern, revision, "--", *PRODUCTION)))
        for revision in (head, RELEASE)
    )
    return sorted(head_names - release_names - {f"EFFECTCRAFT_{name}" for name in TRIALS.values()})


def inventory_counts(rows):
    controls = {row["control"] for row in rows}
    return dict(trials=len(rows), distinct_controls=len(controls),
                environment_switches=sum(name.startswith("EFFECTCRAFT_") for name in controls))


def screen(rows, cases, hashes, mac):
    for row in rows:
        if row["binary"] not in hashes or row.get("sha256") != hashes[row["binary"]]:
            raise ValueError("unexpected binary")
    # One run.py invocation exhausts each case before starting the next.
    # Grouping first would hide jobs inserted between the arms of a pair.
    block = 2 * REPEAT
    ordered = [tuple(row["case"]) for row in rows] == [
        case for case in cases for _ in range(block)
    ]
    verdicts = compare.summarize(rows, cases, "base", "stock", REPEAT,
                                 mac_counters=mac, host_counters=not mac)
    results = []
    for index, (case, status, pairs) in enumerate(verdicts):
        if pairs is not None and not ordered:
            status, pairs = "INVALID_SCHEDULE", None
        captured = rows[index * block:(index + 1) * block]
        if pairs is not None:
            scene, codec, width, height, _ = case
            # run.py reverses the starting arm every case and every pair.
            for position, row in enumerate(captured):
                rep, arm = divmod(position, 2)
                expected = ("base", "stock")[(index + rep + arm) % 2]
                if (row["threads"] != THREADS or type(row["rep"]) is not int
                        or row["rep"] != rep or row["binary"] != expected):
                    status, pairs = "INVALID_SCHEDULE", None
                    break
                # Matching arms can both describe the wrong export.
                try:
                    run.validate_stream(row["video"], (width, height), codec, scene == "alpha")
                except ValueError:
                    status, pairs = "INVALID_STREAM", None
                    break
        # run.measure brackets the entire child lifetime, including the
        # export clock. Check each job before medians can hide a bad sample.
        if pairs is not None and any(row["wall_s"] > row["process_s"] for row in captured):
            status, pairs = "INVALID_TIMING", None
        reasons = [] if status == "FILE_MATCH" else [status]
        metrics = {}
        if pairs is not None:
            valid_samples = True
            for key in ("wall_s", "process_s", "cpu_s", "max_rss_kib", "size"):
                values = [[row.get(key) for row in group] for group in pairs]
                types = (int,) if key in ("size", "max_rss_kib") else (int, float)
                if any(type(v) not in types or not 0 < v < float("inf")
                       for group in values for v in group):
                    valid_samples = False
                    reasons.append(f"invalid {key}")
                    continue
                base, stock = values
                metrics[key] = [median(base), median(stock)]
                increased = any(b > a for a, b in zip(base, stock))
                if key in ("size", "max_rss_kib") and increased:
                    reasons.append(f"increased {key}")
                if key == "size" and status == "FILE_MATCH" and len(set(base + stock)) != 1:
                    valid_samples = False
                    if not increased:
                        reasons.append("inconsistent file size")
                if key in ("wall_s", "process_s") and median(b / a for a, b in zip(base, stock)) > 1:
                    reasons.append(f"slower {key}")
            if not valid_samples:
                metrics.clear()
        evidence = "measured CPU pairs" if metrics else "no reportable pairs"
        results.append(dict(case=case, status=status, blockers=reasons, evidence=evidence,
                            medians_base_stock=metrics))
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", nargs=2, type=Path, metavar=("BUILD_DIR", "NEW_RESULTS_DIR"),
                        help="use archived base and stock binaries from the README build loop")
    args = parser.parse_args()
    head = git("rev-parse", "HEAD")
    controls = inventory(head)
    report = dict(expected_sources={"base": RELEASE, "stock": head}, reviewed=REVIEWED,
                  controls=controls, inventory_counts=inventory_counts(controls),
                  unreviewed_switches=unreviewed(head),
                  evidence="static guard review")
    if not args.run:
        print(json.dumps(report, indent=2))
        return 0

    build, out = args.run
    build = build.resolve(strict=True)
    if sys.platform not in ("darwin", "linux"):
        parser.error("live counters require Darwin or Linux wait4")
    if git("status", "--porcelain", "--untracked-files=no"):
        parser.error("use a clean checkout for measurement")
    mac = sys.platform == "darwin"
    hashes = {side: run.digest(build / side) for side in ("base", "stock")}
    if hashes["base"] == hashes["stock"] or head == RELEASE:
        parser.error("identical arms")
    out.mkdir()
    report.update(host=platform.platform(), machine=platform.machine(), binaries=hashes,
                  regime=f"fresh process CPU, {THREADS} Rayon threads", pairs_per_case=REPEAT)
    (out / "manifest.json").write_text(json.dumps(report, indent=2))
    receipts = out / "jobs.jsonl"
    result = subprocess.run([sys.executable, "-B", run.__file__, "--cpu",
                             "--mac-counters" if mac else "--host-counters",
                             "--threads", str(THREADS), "--repeat", str(REPEAT),
                             receipts, build / "base", build / "stock"])
    rows = [json.loads(line) for line in receipts.read_text().splitlines()]
    cases = screen(rows, run.SMOKE, hashes, mac)
    if any(run.digest(build / side) != digest for side, digest in hashes.items()):
        raise ValueError("binary changed during capture")
    blocked = result.returncode != 0 or any(case["blockers"] for case in cases)
    verdict = "HOLD" if blocked else "SCREEN_ONLY"
    (out / "screen.json").write_text(json.dumps(dict(verdict=verdict, cases=cases), indent=2))
    print(verdict, out)
    return int(blocked)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as exc:
        sys.exit(f"HOLD: {exc}")
