"""Offline H07 cross-export replay. See eligibility.md for the trace contract."""
import argparse
from collections import defaultdict
import json
from pathlib import Path

# Original procedural workloads inspired by the project's export census.
# (scene, number of six-frame shots, model cost per frame)
SCENES = (
    ("title", 30, 2), ("grid", 20, 3), ("cards4k", 30, 8),
    ("demo-dense", 12, 6), ("moving", 24, 3), ("matte-blur", 20, 7),
    ("track-matte", 16, 4), ("adjustment5", 32, 6), ("covered", 8, 2),
    ("empty-precomp", 10, 1), ("expression", 24, 5), ("cuts-only", 60, 2),
    ("multi-offset", 42, 4), ("grain4k", 48, 12), ("screen", 30, 3),
    ("movinglong", 90, 3), ("alpha", 15, 2), ("zoom4k", 30, 9),
    ("titlemb", 30, 5), ("smart-cut", 45, 2),
)


MIXES = {
    "balanced": ("cold", "repeat", "small", "ripple", "global"),
    "no-repeat": ("cold", "cold", "small", "ripple", "global"),
    "cold-heavy": ("cold",) * 4 + ("ripple",),
    "cold-dominant": ("cold",) * 9 + ("ripple",),
    "global-heavy": ("cold", "repeat", "global", "global", "global"),
}


def synthetic(mix="balanced"):
    for scene, count, cost in SCENES:
        shots = list(range(count))
        mid = count // 2
        for arm in ("PNG", "HEVC-CQ", "AV1-CQ", "AVC-placed", "HW"):
            def export(sequence, kind):
                pieces = []
                for pos, shot in enumerate(sequence):
                    # One picture changed in a shot. A global dependency
                    # change invalidates every picture, even for PNG.
                    frames = [f"{shot}.{i}" for i in range(6)]
                    if kind == "global" or (kind == "small" and scene == "expression"):
                        frames = [f"new-{frame}" for frame in frames]
                    elif kind == "small" and pos == mid:
                        frames[2] += "-changed"
                    if arm == "PNG":
                        pieces.extend([frame, cost] for frame in frames)
                    else:
                        key = "/".join(frames)
                        if arm == "AVC-placed":
                            key = f"{pos}:{key}"
                        pieces.append([key, cost * 6])
                if arm == "HW":
                    pieces = [["/".join(key for key, _ in pieces), cost * 6 * len(sequence)]]
                return dict(kind=kind, contract=arm, wait=cost * (6 * len(sequence) + 2),
                            pieces=pieces)

            first = export(shots, "cold")
            for slot, edit in enumerate(MIXES[mix]):
                suffix = str(slot) if edit in MIXES[mix][:slot] else ""
                sequence = shots[:mid] + [-1] + shots[mid:] if edit == "ripple" else shots
                exports = [first] if edit == "cold" else [first, export(sequence, edit)]
                yield dict(id=f"{scene}/{arm}/{edit}{suffix}", scene=scene, exports=exports)


def token(value):
    if not isinstance(value, str) or not value.strip():
        raise ValueError("expected a nonempty identifier")
    return value


def positive(value):
    if type(value) is not int or value <= 0:
        raise ValueError("expected positive integer wait or cost")
    return value


def replay(trace):
    seen = set()
    rows = []
    if not isinstance(trace["exports"], list) or not trace["exports"]:
        raise ValueError("empty history")
    for index, job in enumerate(trace["exports"]):
        kind = job["kind"]
        if kind not in ("cold", "repeat", "small", "ripple", "global", "edited") or (
                (kind == "cold") != (index == 0)):
            raise ValueError("each history must begin with its only cold export")
        contract = token(job["contract"])
        wait = positive(job["wait"])
        pieces = job["pieces"]
        if not isinstance(pieces, list):
            raise ValueError("expected a list of pieces")
        current = set()
        saved = assigned = 0
        for piece in pieces:
            if not isinstance(piece, list) or len(piece) != 2:
                raise ValueError("expected [identity, cost]")
            key, cost = piece
            assigned += positive(cost)
            if key is not None:
                identity = (contract, token(key))
                if identity in seen:
                    saved += cost
                current.add(identity)
        if assigned > wait:
            raise ValueError("piece costs exceed baseline wait")
        hits = len(current & seen)
        seen.update(current)
        rows.append((kind, contract, wait, saved, hits))
    return rows


def percent(part, total):
    return round(100 * part / total, 5) if total else None


def summary(rows):
    wait = sum(row[2] for row in rows)
    saved = sum(row[3] for row in rows)
    edited = [row for row in rows if row[0] not in ("cold", "repeat")]
    helped = sum(row[3] > 0 for row in edited)
    sensitivity = {}
    for rate in (1, .5, .25):
        expected = sum(1 - (1 - rate) ** row[4] for row in edited)
        sensitivity[str(rate)] = dict(wait_pct=percent(rate * saved, wait),
                                      edited_pct=percent(expected, len(edited)))
    return dict(exports=len(rows), edited=len(edited), benefited=helped, wait=wait,
                saved=saved, sensitivity=sensitivity,
                tenfold_ceiling=sum(10 * row[3] >= 9 * row[2] for row in rows))


def report(traces):
    groups = defaultdict(list)
    details = {}
    for trace in traces:
        name = token(trace["id"])
        if name in details:
            raise ValueError("duplicate trace id")
        scene = token(trace["scene"])
        rows = replay(trace)
        details[name] = summary(rows)
        for row in rows:
            kind, contract = row[:2]
            groups["all"].append(row)
            groups["scene/" + scene].append(row)
            groups["contract/" + contract].append(row)
            groups["kind/" + kind].append(row)
            if kind != "cold":
                groups["iterative"].append(row)
    if not details:
        raise ValueError("no traces")
    totals = summary(groups["all"])
    verdict = "insufficient"
    if len(details) >= 500 and totals["edited"]:
        kill = (10 * totals["saved"] < totals["wait"] or
                100 * totals["benefited"] < 15 * totals["edited"])
        verdict = "kill" if kill else "survives"
    shares = sorted(d["saved"] / d["wait"] for d in details.values())
    return dict(traces=len(details), model_gate=verdict, totals=totals,
                trace_saved_pct={f"p{p}": round(100 * shares[(len(shares)*p-1)//100], 5)
                                 for p in (50, 90)},
                groups={key: summary(rows) for key, rows in groups.items() if key != "all"},
                histories=details)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", nargs="?", type=Path, help="JSONL histories (default synthetic)")
    parser.add_argument("--mix", choices=MIXES)
    args = parser.parse_args()
    if args.input and args.mix:
        parser.error("--mix applies only to synthetic histories")
    try:
        if args.input:
            with args.input.open(encoding="utf8") as stream:
                result = report(json.loads(line) for line in stream)
        else:
            mix = args.mix or "balanced"
            result = report(synthetic(mix))
            result["mix"] = mix
    except (KeyError, TypeError, ValueError, OSError) as error:
        parser.error(str(error))
    result["basis"] = "external, modelled savings" if args.input else "synthetic, modelled costs and savings"
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
