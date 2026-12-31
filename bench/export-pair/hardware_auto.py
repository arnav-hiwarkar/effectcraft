"""Post-install replay of one calibrated operating point. Never writes installation files."""
import argparse
import json
import math
import os
import re
from pathlib import Path
from statistics import median
import subprocess
import tempfile

from hardware_corpus import Cohort, admitted_rates, scenes
from hardware_rd import ORDER, block_speedups, read_capture
from hardware_table import pinned
from run import digest


# AVC and HEVC settings from export::pipeline::describe_encoder.
# Accept short codec labels too, but never an additional route or provider.
_SOFTWARE_PREFIX = re.compile(
    r"H\.264(?:, [0-9]+ kbps)?"
    r"|HEVC(?: \(H\.265\))?(?:, profile Main(?: 10)?, (?:[0-9]+ kbps|constant quality [0-9]+))?"
)


# hardware_export rejects reused frames and emits the entire software label.
# Keep these counters in export::pipeline order. Unknown suffixes need review.
_SOFTWARE_COUNTERS = re.compile(
    r"(?:, [0-9]+ exact CPU preview lookup hits)?"
    r"(?:, [0-9]+ cached inputs re-encoded)?"
    r"(?:, [0-9]+ direct CPU row packs)?"
    r"(?:, [0-9]+ direct CPU Main10 packs)?"
    r"(?:, [0-9]+ matte encodes reused)?"
    r"(?:, repeated groups planned [0-9]+ frames, loaded [0-9]+)?"
    r"(?:, in-movie replay planned [0-9]+ frames, muxed [0-9]+)?"
)


_CALIBRATION_MISS = "no matching hardware quality calibration"


def stale_refusal(row, api):
    marker = ", built-in software encoder (hardware encoding was not used: "
    label = row.get("encoder")
    if (not isinstance(label, str) or row.get("encoder_report", label) != label
            or label.count(marker) != 1):
        return False
    prefix, _, detail = label.partition(marker)
    cause = _CALIBRATION_MISS
    # VT wraps the common refusal inside its prepared-settings diagnostic.
    if api.casefold() == "videotoolbox":
        cause = f"VT rate v1 probe or prepared settings unconfirmed ({cause})"
    refusal = f"{api} {cause})"
    return (_SOFTWARE_PREFIX.fullmatch(prefix) is not None
            and detail[:len(refusal)].casefold() == refusal.casefold()
            and _SOFTWARE_COUNTERS.fullmatch(detail[len(refusal):]) is not None)


def confirm(arm, row, expected, key, movie_hash, api):
    if row["frames"] != expected["frames"] or row["renderer_identity"] != expected["renderer_identity"]:
        raise ValueError(f"{arm}: different frame count or renderer")
    if arm == "auto":
        if (row["choice"] != expected["choice"] or row["probe"] != expected["probe"]
                or row["calibration_key"] != key or row["probe"]["pair_key"] != int(key, 16)):
            raise ValueError("Auto did not open the calibrated device and settings")
    else:
        choices = {"BuiltInDefault"} if arm == "software" else {"OpenDeclined"}
        if arm == "stale" and not stale_refusal(row, api):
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


def calibration_coverage(job, records, quality):
    # One pinned sweep has one length. Bounds alone would hide screened-out
    # rates, and the installed replay only verifies one of the exact keys.
    sweep = Cohort()
    for record in records[1:-1]:
        sweep.observe(record["target"], record["arm"], record["run"])
    rates = sorted(admitted_rates(sweep.keys, quality))
    by_key = {row["key"]: row for row in quality}
    for rate in rates:
        row = by_key[f"{sweep.keys[rate]:016x}"]
        expected = dict(codec=job.codec, bit_depth=8, width=job.size[0], height=job.size[1],
                        frames=job.frames, kbps=rate)
        if row.get("workload") is not None and row["workload"] != expected:
            raise ValueError("candidate workload differs from the captured operating point")
    return dict(frames=job.frames, candidate_kbps_range=[rates[0], rates[-1]],
                candidate_kbps=rates, excluded_kbps=sorted(set(sweep.keys) - set(rates)))


def verified_routes(controls, runs, captured_runs, version):
    # Called only for pinned evidence and confirmed replay. The forced probe
    # belongs to the original capture, never to installed Auto discovery.
    def route(arm, count):
        control = controls["head" if arm in ("hardware", "auto") else "base"]
        choice = "OpenDeclined" if arm == "stale" else control["choice"]
        result = dict(choice=choice, runs=count, movie_sha256=control["movie_sha256"])
        if version == 2:
            result.update(requested="auto" if arm == "stale" else arm,
                          actual="external" if control["probe"] is not None else "software",
                          source="capture" if arm == "hardware" else "installed",
                          fallback_reason=_CALIBRATION_MISS if arm == "stale" else None)
        return result

    routes = dict(software=route("software", runs), auto=route("auto", runs), stale=route("stale", 1))
    if version == 2:
        routes["hardware"] = route("hardware", captured_runs)
    return routes


# A repeated field can hide a contradictory route at any nesting level.
def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate calibration receipt field")
    return fields


def check_prior(path, point, controls, captured_runs):
    # A prior footer is an expectation, never authority to select a helper,
    # install a table or carry a speed verdict into a fresh run.
    with path.open() as prior:
        last = ""
        for line in prior:
            last = line

    footer = json.loads(last, object_pairs_hook=unique_fields)
    previous = footer.get("calibration_receipt") if isinstance(footer, dict) else None

    # Python equality conflates integer counts with booleans and floats.
    def matches(field, value):
        return json.dumps(previous.get(field), sort_keys=True) == json.dumps(value, sort_keys=True)

    if (not isinstance(previous, dict) or footer.get("complete") is not True or footer.get("route_verified") is not True
            or any(not matches(k, v) for k, v in point.items())):
        raise ValueError("missing or mismatched installed calibration receipt")
    screen = previous.get("speed_screen")
    if screen not in ("unmeasured", "pass", "hold"):
        raise ValueError("unknown calibration speed screen")
    runs = 1 if screen == "unmeasured" else ORDER.count("head")
    version = previous.get("version")
    if type(version) is not int or version not in (1, 2):
        raise ValueError("unknown calibration receipt version")
    expected = verified_routes(controls, runs, captured_runs, version)
    if not matches("routes", expected):
        raise ValueError("prior routes differ from scored evidence")
    # Early v1 receipts predate decline counters. Any supplied counts must
    # agree with a completed replay, including exactly one negative control.
    if version == 2 or "declines" in previous:
        if not matches("declines", dict(auto=0, stale=1)):
            raise ValueError("missing or conflicting calibration decline counts")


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
            or table.get("render_node") != identity.get("render_node")):
        raise ValueError("different calibration device")
    coverage = calibration_coverage(job, records, table["quality"])
    if args.kbps not in coverage["candidate_kbps"]:
        raise ValueError("operating point absent from this device's candidate")
    point = dict(cohort_sha256=args.sha256, candidate_sha256=candidate_hash,
                 helper_sha256=identity["binaries"]["helper"], api=identity["api"],
                 generation=identity["generation"], key=key, scene=args.scene,
                 workload=dict(codec=job.codec, bit_depth=8, width=job.size[0], height=job.size[1],
                               frames=job.frames, kbps=args.kbps))
    if args.replay_calibration:
        check_prior(args.replay_calibration, point, controls, len(captured["head"]))
    exe, project = args.executable.resolve(), args.project.resolve()
    env = os.environ.copy()
    for name in ("EFFECTCRAFT_HW_PAIR_V1", "EFFECTCRAFT_HW_PAIR_GENERATION", "EFFECTCRAFT_AUTO_HARDWARE"):
        env.pop(name, None)
    # Use the installed default, including discovery and live qualification.
    # No probe selector, helper path or table location goes into this command.
    with args.receipt.open("x") as receipt, tempfile.TemporaryDirectory(dir=args.receipt.resolve().parent) as td:
        def emit(**data):
            print(json.dumps(data, allow_nan=False), file=receipt, flush=True)

        emit(cohort_sha256=args.sha256, candidate_sha256=candidate_hash, scene=args.scene,
             kbps=args.kbps, key=key, project_sha256=job.sha256["project"], executable_sha256=job.sha256["hardware"])
        arms = {"base": "software", "head": "auto"}
        order = [arms[a] for a in ORDER] if args.measure else ["software", "auto"]
        replay = {"software": [], "auto": [], "stale": []}
        declines = {"auto": 0, "stale": 0}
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
                env=child, timeout=3600), object_pairs_hook=unique_fields)
            actual = digest(movie)
            movie.unlink()
            counters = {}
            if args.calibration_receipt:
                if arm in declines and row["choice"] in ("OpenDeclined", "DeclinedBeforeDispatch"):
                    declines[arm] += 1
                # Persist before confirmation so unexpected declines survive a failed audit.
                counters["declines"] = declines
            emit(arm=arm, run=row, movie_sha256=actual, **counters)
            if arm != "software" and (row.get("installed_helper_sha256") != identity["binaries"]["helper"]
                                      or row.get("installed_table_sha256") != candidate_hash):
                raise ValueError("installed helper or calibration differs from the measured candidate")
            confirm(arm, row, controls["head" if arm == "auto" else "base"], key, actual, identity["api"])
            replay[arm].append(row)
        pinned(exe, job.sha256["hardware"])
        pinned(project, job.sha256["project"])
        pinned(candidate, candidate_hash)
        pinned(index, args.sha256)
        result = decision_table(captured, replay) if args.measure else {}
        if args.calibration_receipt:
            routes = verified_routes(controls, len(replay["auto"]), len(captured["head"]), version=2)
            result["calibration_receipt"] = dict(
                version=2, **point, routes=routes, declines=declines,
                speed_screen=("hold" if result["hold"] else "pass") if args.measure else "unmeasured",
            )
        emit(complete=True, route_verified=True, calibration_coverage=coverage, **result)
        if result.get("hold"):
            raise SystemExit(", ".join(result["hold"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "sha256", "executable", "project", "scene", "kbps", "receipt"):
        parser.add_argument(name, type=int if name == "kbps" else str if name in ("sha256", "scene") else Path)
    parser.add_argument("--measure", action="store_true", help="run five software/Auto ABBA blocks before stale fallback")
    parser.add_argument("--calibration-receipt", action="store_true",
                        help="include verified calibration, exact workload and routes in the final JSONL row")
    parser.add_argument("--replay-calibration", type=Path, metavar="JSONL",
                        help="require a matching previous --calibration-receipt before fresh installed replay")
    args = parser.parse_args()
    if args.replay_calibration and not args.calibration_receipt:
        parser.error("--replay-calibration requires --calibration-receipt")
    audit(args)


if __name__ == "__main__":
    main()
