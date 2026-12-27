"""Post-install replay of one calibrated operating point. Never writes installation files."""
import argparse
import json
import math
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile

from hardware_corpus import scenes
from hardware_rd import ORDER, block_speedups, read_capture
from hardware_table import pinned
from run import digest


def confirm(arm, row, expected, key, movie_hash, api):
    if row["frames"] != expected["frames"] or row["renderer_identity"] != expected["renderer_identity"]:
        raise ValueError(f"{arm}: different frame count or renderer")
    if arm == "auto":
        if (row["choice"] != expected["choice"] or row["probe"] != expected["probe"]
                or row["calibration_key"] != key or row["probe"]["pair_key"] != int(key, 16)):
            raise ValueError("Auto did not open the calibrated device and settings")
    else:
        choices = {"BuiltInDefault"} if arm == "software" else {"OpenDeclined"}
        if arm == "stale":
            # The pinned candidate contains exactly one provider. Ignore trailing
            # export counters, but never credit another adapter's refusal.
            marker = ", built-in software encoder (hardware encoding was not used: "
            reason, closed, _ = row.get("encoder", "").partition(marker)[2].partition(")")
            if not closed or reason.casefold() != f"{api} no matching hardware quality calibration".casefold():
                raise ValueError(f"software fallback did not establish a {api} calibration rejection")
        if row["choice"] not in choices or row["probe"] is not None or row["calibration_key"] is not None:
            raise ValueError(f"{arm}: expected a software result")
    if movie_hash != expected["movie_sha256"]:
        raise ValueError(f"{arm}: bytes differ from scored evidence, require independent review")


def decision_table(capture, replay):
    # Auto hashes the installed files after rendering. Compare whole queue
    # calls, never mix process wall with a clock excluding those audit reads.
    def compare(rows, control, trial):
        base, head = rows[control], rows[trial]
        blocks = block_speedups(base, head, "render_call_s")
        slower = sum(h["render_call_s"] > b["render_call_s"] for b, h in zip(base, head, strict=True))
        return dict(paired_speed_vs_software=median(blocks), block_speedups=blocks,
                    slower_pairs=slower, pairs=len(base))

    def summarize(runs):
        times = [r.get("render_call_s") for r in runs]
        if any(type(t) not in (int, float) or not math.isfinite(t) or t <= 0 for t in times):
            raise ValueError("invalid render call duration")
        return dict(choice=runs[0]["choice"], median_render_call_s=median(times), runs=len(times))

    hardware = summarize(capture["head"])
    hardware["control"] = summarize(capture["base"])
    hardware.update(compare(capture, "base", "head"))
    installed = {arm: summarize(rows) for arm, rows in replay.items()}
    auto = installed["auto"]
    auto.update(compare(replay, "software", "auto"))
    hold = []
    if auto["paired_speed_vs_software"] < 1.5:
        hold.append("installed Auto below 1.5x")
    if auto["slower_pairs"] * 10 > auto["pairs"]:
        hold.append("installed Auto slower in over 10% of pairs")
    return dict(regime="cold/HW", captured_hardware=hardware, installed=installed, hold=hold)


def fleet_screen(command, env, verify, emit, project_hash):
    # The pinned example owns scheduling, overlap checks and timing. Keep
    # batch results separate from render-call timings, even on a speed hold.
    result = subprocess.run(command, env=env, stdout=subprocess.PIPE, check=False)
    rows = [json.loads(line) for line in result.stdout.splitlines()]
    for row in rows:
        emit(fleet=row)
    result.check_returncode()
    if not rows or rows[-1].get("project_sha256") != project_hash:
        raise ValueError("missing or mismatched fleet summary")
    summary = rows.pop()
    jobs = summary["jobs_per_batch"]
    if jobs != 8 or len(rows) != 5 * (3 * jobs + 1):
        raise ValueError("incomplete installed fleet trial")
    for round_id in range(5):
        start = round_id * (3 * jobs + 1)
        if rows[start + 3 * jobs].get("round") != round_id:
            raise ValueError("missing fleet round")
        for row in rows[start:start + 3 * jobs]:
            lane = row["lane"]
            if lane not in (0, 1):
                raise ValueError("unexpected fleet lane")
            verify("auto" if lane else "software", row, row["file_sha256"])
    return summary


def audit(args):
    root = args.root.resolve()
    index = root / "cohort.json"
    pinned(index, args.sha256)
    cohort = json.loads(index.read_text())
    identity = cohort["identity"]
    if args.scene not in scenes(cohort["size"]):
        raise ValueError("scene not in calibration corpus")
    scene = root / args.scene
    capture = scene / "capture"
    pinned(capture / "capture.jsonl", cohort["captures"][args.scene])
    job, records, _ = read_capture(capture, scene / "source.i420")
    if job.calibration != identity or job.sha256["hardware"] != identity["binaries"]["hardware"]:
        raise ValueError("different calibration session")
    captured = {arm: [r["run"] for r in records[1:-1] if r["target"] == args.kbps and r["arm"] == arm]
                for arm in ("base", "head")}
    if not all(captured.values()):
        raise ValueError("unmeasured rate")
    controls = {arm: rows[0] for arm, rows in captured.items()}
    key = controls["head"]["calibration_key"]
    candidate = root / "candidate.json"
    candidate_hash = digest(candidate)
    table, = json.loads(candidate.read_text())
    if (table["api"] != identity["api"] or table["generation"] != identity["generation"]
            or not key or sum(row["key"] == key for row in table["quality"]) != 1):
        raise ValueError("operating point absent from this device's candidate")
    exe, project = args.executable.resolve(), args.project.resolve()
    env = os.environ.copy()
    for name in ("EFFECTCRAFT_HW_PAIR_V1", "EFFECTCRAFT_HW_PAIR_GENERATION", "EFFECTCRAFT_AUTO_HARDWARE"):
        env.pop(name, None)
    # Use the installed default, including discovery and live qualification.
    # No probe selector, helper path or table location goes into this command.
    with args.receipt.open("x") as receipt, tempfile.TemporaryDirectory(dir=args.receipt.resolve().parent) as td:
        def emit(**data):
            print(json.dumps(data, allow_nan=False), file=receipt, flush=True)

        def verify(arm, row, actual):
            if arm != "software" and (row.get("installed_helper_sha256") != identity["binaries"]["helper"]
                                      or row.get("installed_table_sha256") != candidate_hash):
                raise ValueError("installed helper or calibration differs from the measured candidate")
            confirm(arm, row, controls["head" if arm == "auto" else "base"], key, actual, identity["api"])

        emit(cohort_sha256=args.sha256, candidate_sha256=candidate_hash, scene=args.scene,
             kbps=args.kbps, key=key, project_sha256=job.sha256["project"], executable_sha256=job.sha256["hardware"])
        arms = {"base": "software", "head": "auto"}
        order = [arms[a] for a in ORDER] if args.measure else ["software", "auto"]
        replay = {"software": [], "auto": [], "stale": []}
        for arm in [*order, "stale"]:
            pinned(exe, job.sha256["hardware"])
            pinned(project, job.sha256["project"])
            movie = Path(td) / f"{arm}.mp4"
            mode = "--control" if arm == "software" else "--auto"
            child = env.copy()
            if arm == "stale":
                child["EFFECTCRAFT_HW_PAIR_GENERATION"] = identity["generation"] + "-mismatch"
            row = json.loads(subprocess.check_output(
                [exe, mode, "-", project, job.comp, movie, job.codec, str(args.kbps)],
                env=child, timeout=3600))
            actual = digest(movie)
            movie.unlink()
            emit(arm=arm, run=row, movie_sha256=actual)
            verify(arm, row, actual)
            replay[arm].append(row)
        result = decision_table(captured, replay) if args.measure else {}
        if args.fleet and not result["hold"]:
            pinned(exe, job.sha256["hardware"])
            pinned(project, job.sha256["project"])
            command = [exe, "--fleet", project, job.comp, job.codec, str(args.kbps), args.fleet.resolve(), "auto"]
            summary = fleet_screen(command, env, verify, emit, job.sha256["project"])
            result["installed_fleet"] = summary
            if not summary["throughput_gate_passed"]:
                result["hold"].append("installed fleet below 1.2x best serial batch")
        pinned(exe, job.sha256["hardware"])
        pinned(project, job.sha256["project"])
        pinned(candidate, candidate_hash)
        pinned(index, args.sha256)
        emit(complete=True, route_verified=True, **result)
        if result.get("hold"):
            raise SystemExit(", ".join(result["hold"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "sha256", "executable", "project", "scene", "kbps", "receipt"):
        parser.add_argument(name, type=int if name == "kbps" else str if name in ("sha256", "scene") else Path)
    parser.add_argument("--measure", action="store_true", help="run five software/Auto ABBA blocks before stale fallback")
    parser.add_argument("--fleet", type=Path, metavar="NEW_DIRECTORY",
                        help="after a passing measurement, retain five rounds of software/installed Auto batches")
    args = parser.parse_args()
    if args.fleet and not args.measure:
        parser.error("--fleet requires --measure")
    audit(args)


if __name__ == "__main__":
    main()
