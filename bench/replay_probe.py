"""Same-binary HEVC Main replay experiment, separate from the broad corpus."""
import hashlib
import json
import re
import traceback
from fractions import Fraction

# ci_gate loads the pinned generator with its required CLI argument.
from ci_gate import LIMITS, census, compare, prepare_run, subset_summary
from corpus_report import digest, integer, read, require
from gen import comp, key
from movie_gate import probe, video_hashes

GROUPS, INTERVAL, FPS = 40, 6, 30
FRAMES = GROUPS * INTERVAL
SCENES = {"alternate": "returning A/B", "pulse": "interrupted A/B", "unique": "unique interiors"}


def switches(side):
    require(side in census.SIDES, "unknown replay arm")
    return {"EFFECTCRAFT_TESSERA": "0", "EFFECTCRAFT_TESSERA_HOLDS": "1",
            "EFFECTCRAFT_PERIOD_REPLAY": "0", "EFFECTCRAFT_SPLICE_REPLAY": str(int(side == "plain"))}


def pose(scene, group):
    if scene == "unique":
        return group
    if scene == "pulse" and group == GROUPS // 2:
        return 2
    return group % 2


def plan_for(scene):
    # Original procedural input. Key every frame so the single interior change
    # cannot affect neighbours through interpolation. No adjacent groups match.
    commands = [comp("Main", 1920, 1080, FRAMES / FPS),
                ("layer.newSolid", dict(name="Ground", color="#163050")),
                ("layer.newSolid", dict(name="Panel", width=320, height=240, color="#ffbf30"))]
    for i in range(FRAMES):
        group, offset = divmod(i, INTERVAL)
        y = 360 + 12 * pose(scene, group) if offset == INTERVAL // 2 else 240
        commands.append(key("transform/position", i / FPS, [300 + 240 * offset, y, 0]))
    args = census.PROJ / f"{scene}.args"
    args.write_text("".join(f"{cmd}\n{json.dumps(params)}\n" for cmd, params in commands))
    project = census.PROJ / f"{scene}.ecproj"
    census.invoke(census.BASE, "--empty", "run", "--args-file", args, "--save-as", project)
    return dict(scene=scene, comp="Main", frames=FRAMES, fmt="hevc",
                opts=["--audio", "off", "--keyint", str(INTERVAL), "--profile", "main",
                      "--rate-control", "quality", "--video-quality", "70"])


def verify_motion(scene, frames):
    require(len(frames) == FRAMES, "missing decoded pictures")
    # Compare the equivalence classes, including the pulse at its exact index.
    # A late mismatch could otherwise be concealed by the right unique count.
    seen = {}
    for group in range(GROUPS):
        start = group * INTERVAL
        pictures = tuple(frames[start:start + INTERVAL])
        require(len(set(pictures)) == INTERVAL, f"frozen motion in group {group}")
        tag = pose(scene, group)
        require(seen.setdefault(tag, pictures) == pictures, f"changed return at group {group}")
    require(len({v[INTERVAL // 2] for v in seen.values()}) == len(seen), "lost interior change")


def check_output(plan, path):
    movie = path / "movie.mp4"
    info = probe(movie, "-show_streams", "-show_packets", "-show_entries",
                 "stream:packet=pts,dts,duration,flags")
    stream, = info["streams"]
    for field, expected in dict(codec_name="hevc", profile="Main", width=1920, height=1080,
                                pix_fmt="yuv420p", color_space="bt709", color_transfer="bt709",
                                color_primaries="bt709", color_range="tv").items():
        require(stream.get(field) == expected, f"unexpected {field}")
    tb = Fraction(stream["time_base"])
    require(tb > 0 and Fraction(stream["avg_frame_rate"]) == FPS and
            stream["duration_ts"] * tb == Fraction(FRAMES, FPS), "wrong timeline")
    packets = info["packets"]
    require(len(packets) == FRAMES, "wrong packet count")
    for i, packet in enumerate(packets):
        require(packet["dts"] == packet["pts"] and packet["pts"] * tb * FPS == i
                and packet["duration"] * tb * FPS == 1, f"wrong packet timing at {i}")
        require(("K" in packet["flags"]) == (i % INTERVAL == 0), f"wrong sync grid at {i}")
    frames = video_hashes(movie, "yuv420p")
    verify_motion(plan["scene"], frames)
    # Start on a replayed group just before the pulse and decode through it.
    start = (GROUPS // 2 - 1) * INTERVAL
    seek = f"{start / FPS:.6f}"
    first, = probe(movie, "-select_streams", "v:0", "-show_packets", "-read_intervals",
                   seek + "%+#1", "-show_entries", "packet=pts,flags")["packets"]
    require(first["pts"] == packets[start]["pts"] and "K" in first["flags"], "wrong seek target")
    require(video_hashes(movie, "yuv420p", seek) == frames[start:], "seek decode mismatch")
    return dict(decoded=hashlib.sha256(json.dumps(frames).encode()).hexdigest(), seek_frame=start)


def replay_counts(encoder):
    if "in-movie replay" not in encoder:
        return 0, 0
    match = re.search(r"in-movie replay planned (\d+) frames, muxed (\d+)(?:,|$)", encoder)
    require(match is not None, "invalid replay receipt")
    return tuple(map(int, match.groups()))


def evaluate(scene, data):
    rows = data["rows"]
    require(len(rows) == census.REPS == 5, "incomplete pairs")
    expected = FRAMES - INTERVAL * len({pose(scene, group) for group in range(GROUPS)})
    outputs, seen, replayed = set(), set(), []
    issues = [issue for issue in data["issues"] if issue != "elapsed regression"]
    for i, pair in enumerate(rows):
        require(tuple(pair) == census.SIDES[::(-1 if i % 2 else 1)], "wrong pair order")
        for side, row in pair.items():
            timing = row["timing"]
            require(timing["frames"] == FRAMES and not row["cache"] and not timing.get("reused_frames")
                    and not timing.get("gpu_fallback_frames"), "incomplete, cached or fallback render")
            for field in ("ns", "kib", "bytes"):
                integer(row[field], field, 1)
            signature = (side, row["ns"], row["kib"], digest(row["digest"]))
            require(signature not in seen, "duplicate measurement")
            seen.add(signature)
            outputs.add((row["digest"], row["bytes"]))
            receipt = timing.get("packet_replay")
            counts = (0, 0)
            if receipt is not None:
                counts = (integer(receipt["planned_frames"], "planned frames", 0, FRAMES),
                          integer(receipt["muxed_frames"], "muxed frames", 0, FRAMES))
                if receipt.get("first_miss") is not None:
                    issues.append(f"pair {i+1} {side} replay miss: {receipt['first_miss']}")
            if counts != replay_counts(timing["encoder"]):
                issues.append(f"pair {i+1} {side} replay receipt disagrees with encoder description")
            target = expected if side == "plain" else 0
            if counts != (target, target):
                issues.append(f"pair {i+1} {side} planned/muxed {counts}, expected {target}")
            if side == "plain":
                replayed.append(counts)
    require({key for key, _ in outputs} == data["checks"].keys(), "missing output checks")
    for check in data["checks"].values():
        require("error" not in check, f"decode failed: {check.get('error')}")
        digest(check["decoded"])
    if len(outputs) != 1:
        issues.append("output changed across trials or arms")
    score, holds = compare(data, SCENES[scene], issues, switches)
    score.update(expected_replay=expected, planned_and_muxed=replayed)
    return score, holds


def main():
    prepare_run("replay", switches)
    # Only this dedicated process uses the new generator and 8-bit decoder.
    census.plan_for = plan_for
    census.check_output = check_output
    scenes, held, errors, projects = {}, {}, {}, set()
    for scene in SCENES:
        try:
            census.run_scene(scene)
            data = read(census.REPORT / f"{scene}.json")
            project = digest(data["sources"][scene + ".ecproj"])
            require(project not in projects, "duplicate project")
            projects.add(project)
            scenes[scene], issues = evaluate(scene, data)
            if issues:
                held[scene] = issues
        except Exception as exc:
            traceback.print_exc()
            errors[scene] = str(exc)
    status = "INCOMPLETE" if errors else "HOLD" if held else "PASS"
    report = dict(status=status, scenes=scenes, held=held, errors=errors,
                  comparison="HEVC Main splice off/on, median paired ratios, disk cache off")
    lines = [f"## HEVC Main replay probe · {status}", "Separate from the broad corpus. Off/on ratios above 1 favour replay.",
             "", "| Scene | Expected replay | Muxed per trial | Wall × | RSS × | Verdict |",
             "|---|---:|---|---:|---:|---|"]
    for name, label in SCENES.items():
        if name in errors:
            lines.append(f"| {label} | — | — | — | — | INCOMPLETE |")
            continue
        s = scenes[name]
        counts = ", ".join(str(n) for _, n in s["planned_and_muxed"])
        lines.append(f"| {label} | {s['expected_replay']} | {counts} | {s['ns']['ratio']:.4f} | "
                     f"{s['kib']['ratio']:.4f} | {'HOLD' if name in held else 'PASS'} |")
    if not errors:
        report["including_held"] = {key: subset_summary(scenes, key, SCENES) for key in LIMITS}
        for metric, score in report["including_held"].items():
            lines.append(f"\n{metric} geometric mean {score['geomean']:.4f}×, "
                         f"worst {score['worst']} at {score['worst_ratio']:.4f}×.")
        report["tenfold_replay"] = not held and all(scenes[name]["ns"]["tenfold_pairs"] == census.REPS
                                                    for name in ("alternate", "pulse"))
        lines.append("\n10× on both repeating cases in every pair with a clean control — "
                     + ("yes" if report["tenfold_replay"] else "no") + ".")
    census.save("gate", report)
    (census.REPORT / "summary.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 2 if errors else 1 if held else 0


if __name__ == "__main__":
    raise SystemExit(main())
