"""Run one calibration cohort, then score and build on a trusted scoring host."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import uuid

from hardware_rd import capture, evaluate, read_capture, validate
from hardware_table import pinned, prepare
from run import digest

ADAPTERS = {"VideoToolbox": "vt-probe", "nvenc": "nvenc-probe", "amf": "amf-probe",
            "vaapi": "vaapi-probe", "qsv": "qsv-probe"}


def scenes(size):
    if size == [3840, 2160]:
        return ("cards4k", "moving4k", "footage4k")
    return ("demo", "title", "cards", "moving", "footage", "heavy")


def write(path, data):
    with path.open("x") as output:
        print(json.dumps(data, sort_keys=True, allow_nan=False), file=output)


def environment(api, generation, node, helper):
    if not re.fullmatch(r"[a-zA-Z0-9._:+-]{1,128}", generation):
        raise ValueError("invalid driver generation")
    env = os.environ.copy()
    env["EFFECTCRAFT_HW_PAIR_GENERATION"] = generation
    env.pop("EFFECTCRAFT_HW_PAIR_V1", None)
    env.pop("EFFECTCRAFT_HW_RENDER_NODE", None)
    if api != "VideoToolbox":
        # Match automatic.rs. PATH selection would generate an unusable key.
        ffmpeg = helper.with_name("ffmpeg.exe" if os.name == "nt" else "ffmpeg")
        if not ffmpeg.is_file():
            raise ValueError("missing packaged ffmpeg beside the installed bridge")
        env["EFFECTCRAFT_HW_FFMPEG"] = str(ffmpeg)
    needs_node = sys.platform.startswith("linux") and api in ("qsv", "vaapi")
    if needs_node:
        if type(node) is not int or not 100 <= node <= 999:
            raise ValueError("Linux QSV/VAAPI needs an explicit render_node number")
        env["EFFECTCRAFT_HW_RENDER_NODE"] = f"/dev/dri/renderD{node}"
    elif node is not None:
        raise ValueError("unexpected render node")
    return env


class Cohort:
    def __init__(self):
        self.keys = {}
        self.renderer = None

    def observe(self, target, arm, row):
        self.renderer = self.renderer or row["renderer_identity"]
        if row["renderer_identity"] != self.renderer:
            raise ValueError("renderer changed across scenes")
        if arm == "head":
            key = row["probe"].get("pair_key")
            if type(key) is not int or not 0 <= key < 2**64 or row["calibration_key"] != f"{key:016x}":
                raise ValueError("missing calibration key, check generation and device identity")
            if self.keys.setdefault(target, key) != key or len(set(self.keys.values())) != len(self.keys):
                raise ValueError("settings key changed across scenes or repeated across bitrates")


def collect(args):
    config = json.loads(args.plan.read_text())
    api, generation, node = config["api"], config["generation"], config.get("render_node")
    if not re.fullmatch("[a-f0-9]{40}", config["head"]):
        raise ValueError("expected exact source head")
    names = scenes(config["size"])
    if set(names) != set(config["scenes"]):
        raise ValueError(f"expected {names}")
    helper = args.helper.absolute()
    env = environment(api, generation, node, helper)
    paths = dict(software=args.software, hardware=args.hardware, helper=helper)
    if api != "VideoToolbox":
        paths["ffmpeg"] = Path(env["EFFECTCRAFT_HW_FFMPEG"])
    jobs = {}
    for name in names:
        entry = config["scenes"][name]
        job = argparse.Namespace(software=args.software, hardware=args.hardware,
                                 probe=f"{ADAPTERS[api]}={helper}", comp=entry["comp"],
                                 project=args.plan.parent / entry["project"],
                                 reference=args.plan.parent / entry["reference"],
                                 **{k: config[k] for k in ("codec", "size", "frames", "kbps")})
        validate(job)
        if not job.project.is_file() or not job.comp or not all(50 <= k <= 100000 for k in job.kbps):
            raise ValueError(f"invalid project, composition or rate for {name}")
        jobs[name] = job

    def identities():
        return {key: digest(path) for key, path in paths.items()}

    identity = dict(head=config["head"], api=api, generation=generation, render_node=node,
                    binaries=identities(), session=uuid.uuid4().hex)
    args.root.mkdir()
    cohort = Cohort()
    hashes = {}
    for name, job in jobs.items():
        directory = args.root / name
        directory.mkdir()
        original = directory / "source.i420"
        shutil.copyfile(job.reference, original)
        job.reference = original
        movies = directory / "capture"
        movies.mkdir()
        capture(job, movies, env=env, calibration=identity, observe=cohort.observe)
        if identity["binaries"] != identities():
            raise ValueError("installation changed during capture")
        hashes[name] = digest(movies / "capture.jsonl")
        print(name, hashes[name], flush=True)
    index = args.root / "cohort.json"
    write(index, dict(identity=identity, size=config["size"], captures=hashes))
    print("Capture only. Cohort SHA-256", digest(index))


def replay(args):
    index = args.root / "cohort.json"
    pinned(index, args.sha256)
    data = json.loads(index.read_text())
    identity = data["identity"]
    names = scenes(data["size"])
    if set(names) != set(data["captures"]):
        raise ValueError("incomplete scene set")
    cohort = Cohort()
    common = None
    cases = {}
    held = []
    for name in names:
        root = args.root / name
        directory = root / "capture"
        expected = data["captures"][name]
        pinned(directory / "capture.jsonl", expected)
        source = root / "source.i420"
        job, records, _ = read_capture(directory, source)
        if (job.calibration != identity or job.size != data["size"] or job.adapter != ADAPTERS[identity["api"]]
                or any(job.sha256[k] != identity["binaries"][k] for k in ("software", "hardware", "helper"))):
            raise ValueError("different runner or installation")
        settings = (job.frames, job.codec, job.kbps)
        common = common or settings
        if common != settings:
            raise ValueError("different ladder, length or codec")
        for record in records[1:-1]:
            cohort.observe(record["target"], record["arm"], record["run"])
        receipt = root / "scores.jsonl"
        if args.action == "score":
            try:
                evaluate(directory, source, args.reducer, receipt, root / "planes", expected)
            except (SystemExit, subprocess.CalledProcessError, ValueError) as error:
                # Keep the other scenes informative even if this one cannot fit
                # a curve. A held or partial receipt is never table evidence.
                print(f"HOLD {name}: {error}", file=sys.stderr)
                held.append(name)
        else:
            cases[name] = dict(capture_sha256=expected, scores_sha256=digest(receipt),
                               verification_sha256=digest(root / "verification.json"))
    if held:
        raise SystemExit(f"Calibration held on {', '.join(held)}")
    if args.action == "score":
        return
    manifest = args.root / "experiment.json"
    data = dict(**identity, scenes=cases, cohort_sha256=args.sha256)
    if manifest.exists():
        if json.loads(manifest.read_text()) != data:
            raise ValueError("existing experiment differs from this evidence")
    else:
        write(manifest, data)
    sha = digest(manifest)
    rows = []
    for name, case in cases.items():
        rows.extend(prepare(args.root, identity["head"], sha, identity["api"], name, case))
    command = [args.builder.resolve(), "--hw-table", identity["api"], identity["generation"], identity["head"], sha]
    if identity["render_node"] is not None:
        command.append(str(identity["render_node"]))
    text = "\n".join(rows) + "\n"
    path = args.root / "rows.tsv"
    if path.exists():
        if path.read_text() != text:
            raise ValueError("existing rows differ from this evidence")
    else:
        with path.open("x") as output:
            output.write(text)
    table = subprocess.check_output(command, input=text, text=True)
    result = json.loads(table)
    if (len(result) != 1 or result[0]["generation"] != identity["generation"]
            or result[0]["api"] != identity["api"] or result[0].get("render_node") != identity["render_node"]
            or not result[0]["quality"]):
        raise ValueError("empty or unrelated calibration result")
    rates = admitted_rates(cohort.keys, result[0]["quality"])
    write(args.root / "candidate.json", result)
    print("Candidate operating points in kbps", *rates)


def admitted_rates(keys, quality):
    admitted = {point["key"] for point in quality}
    rates = [rate for rate, key in keys.items() if f"{key:016x}" in admitted]
    if not rates or len(rates) != len(quality):
        raise ValueError("builder returned missing, unmeasured or repeated calibration keys")
    return rates


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="action", required=True)
    collect_args = modes.add_parser("capture")
    for name in ("plan", "software", "hardware", "helper", "root"):
        collect_args.add_argument(name, type=Path)
    for action, binary in (("score", "reducer"), ("table", "builder")):
        sub = modes.add_parser(action)
        sub.add_argument("root", type=Path)
        sub.add_argument("sha256")
        sub.add_argument(binary, type=Path)
    args = parser.parse_args()
    args.root = args.root.resolve()
    if args.action == "capture":
        collect(args)
    else:
        replay(args)


if __name__ == "__main__":
    main()
