"""Compare one private H.264 cache history to fresh exports of both picture revisions."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from run import decode, digest, job_env


def compare(label, reference, candidate):
    expected, actual = reference["pictures"], candidate["pictures"]
    different = [i for i, (a, b) in enumerate(zip(expected, actual, strict=True)) if a != b]
    if different:
        raise ValueError(f"{label}: first mismatch at frame {different[0]} ({len(different)} total)")
    if reference["sha256"] != candidate["sha256"]:
        raise ValueError(f"{label}: movie bytes changed with identical pictures")


def audit_seal(prior, key):
    """Recheck the validated silent movie on disk without ever replaying it."""
    if prior is None:
        return "no_prior"
    prior_key, validated, movie = prior
    if prior_key[0] != key[0]:
        return "project_changed"
    if prior_key[1] != key[1]:
        return "comp_changed"
    try:
        current = digest(movie)
    except OSError:
        return "unreadable"
    return "eligible" if current == validated["sha256"] else "bytes_changed"


def shadow(binary, seed, revision, comp, size, frames, *, copy_seed=False, identity_shadow=False,
           sealed_track_audit=False, same_path_edit=False, undo_redo=False, preserve_mtime=False,
           switch_comp=None, watch_media=()):
    if frames <= 0:
        raise ValueError("expected a positive frame count")
    if switch_comp is not None:
        if revision is not None or same_path_edit or undo_redo or preserve_mtime:
            raise ValueError("composition switch requires one project without overwrite options")
        if not switch_comp.strip() or switch_comp == comp:
            raise ValueError("expected a different composition")
        revision = seed
        sealed_track_audit = True
    elif revision is None:
        raise ValueError("provide a revision or --switch-comp")
    same_path_edit = same_path_edit or undo_redo or preserve_mtime
    watched = dict.fromkeys(("watched media", path) for path in watch_media)
    media_count = len(watched)
    sealed_track_audit = sealed_track_audit or same_path_edit or bool(media_count)
    identity_shadow = identity_shadow or sealed_track_audit or copy_seed
    if identity_shadow:
        binary = Path(binary).absolute()
        watched["CLI binary", binary] = None
    seals = {"eligible": 0, "no_prior": 0, "project_changed": 0, "unreadable": 0, "bytes_changed": 0}
    if switch_comp is not None:
        seals["comp_changed"] = 0
    rows = {}
    env = job_env(4)
    prior = None
    counts = {"match": 0, "mismatch": 0, "decline": 0}

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)

        baseline = None
        fixed_digest = digest(seed) if switch_comp is not None else None

        def check_inputs(label):
            # Reopen each path across the whole history, including fresh controls.
            for (kind, path), expected in watched.items():
                try:
                    if not path.is_file():
                        raise ValueError(f"{label}: {kind} unreadable: {path}")
                    current = digest(path)
                except OSError as error:
                    raise ValueError(f"{label}: {kind} unreadable: {path}") from error
                if expected is None:
                    watched[kind, path] = current
                elif current != expected:
                    raise ValueError(f"{label}: {kind} changed: {path}")

        def render(label, project, *, selected=comp, reference=None, repeat=False):
            nonlocal prior
            if preserve_mtime:
                current = project.stat()
                if (current.st_size, current.st_mtime_ns) != (baseline.st_size, baseline.st_mtime_ns):
                    raise ValueError(f"{label}: project size or mtime differs from seed")
            # Only compare inside this fixed CLI/recipe history. Project bytes
            # cannot attest external media. Always render and check the oracle.
            audit = identity_shadow and reference is not None
            fingerprint = digest(project) if identity_shadow else None
            if fixed_digest is not None and fingerprint != fixed_digest:
                raise ValueError(f"{label}: project changed during composition switch")
            if audit and fingerprint != reference["project_digest"]:
                raise ValueError(f"{label}: project changed since fresh export")
            key = (fingerprint, selected) if audit else None
            predicted = key is not None and prior is not None and prior[0] == key
            if sealed_track_audit and key is not None:
                reason = audit_seal(prior, key)
                seals[reason] += 1
            movie = root / f"{label}.mp4"
            command = [binary, "render", "--json", "--project", project, "--comp", selected,
                       "--format", "h264", "--video-encoder", "software",
                       "--audio", "off", "--out", movie]
            if reference is not None:
                command.extend(["--disk-cache", root / "cache"])
            check_inputs(label)
            receipt = json.loads(subprocess.check_output(command, env=env, timeout=900))
            item, = receipt["rendered"]
            timing = item["timing"]
            hits = timing.get("reused_frames", 0)
            if item["comp"] != selected or type(timing["frames"]) is not int or timing["frames"] != frames:
                raise ValueError(f"{label}: unexpected composition or frame count")
            try:
                # Bind the decoded pictures and the recorded bytes to one
                # stable movie, including on fresh controls.
                before = digest(movie) if identity_shadow else None
                info, pictures = decode(movie, size, "h264", False, silent=True)
                if info["pix_fmt"] != "yuv420p" or len(pictures) != frames:
                    raise ValueError(f"{label}: wrong pixel format or incomplete decode")
                movie_digest = digest(movie)
                if before is not None and movie_digest != before:
                    raise ValueError(f"{label}: movie changed during decode")
                rows[label] = dict(sha256=movie_digest, reused_frames=hits)
                result = dict(**rows[label], pictures=pictures, project_digest=fingerprint)
                if reference is not None:
                    compare(label, reference, result)
                if predicted:
                    compare(f"{label} prior prediction", reference, prior[1])
            except ValueError as error:
                if key is None:
                    raise
                counts["mismatch"] += 1
                detail = f"{error} identity_shadow={json.dumps(counts)}"
                if sealed_track_audit:
                    detail += f" sealed_track_audit={json.dumps(seals)}"
                raise ValueError(detail) from error
            check_inputs(label)
            if type(hits) is not int or hits != (frames if repeat else 0):
                raise ValueError(f"{label}: unexpected reuse ({hits})")
            # An edit after the CLI reads its input can leave both movies
            # identical. Reject persistent drift before counting a match or seal.
            if identity_shadow and digest(project) != fingerprint:
                raise ValueError(f"{label}: project changed during export")
            if key is not None:
                verdict = "match" if predicted else "decline"
                rows[label]["identity"] = verdict
                counts[verdict] += 1
                if sealed_track_audit:
                    rows[label]["seal"] = reason
                # Seal only after the independent picture, byte and reuse gates.
                prior = (key, result, movie)
            return result

        def stage(project):
            if not same_path_edit:
                return project
            # Keep one private path across edits, including restored revisions.
            working = root / "working.ecproj"
            shutil.copyfile(project, working)
            if preserve_mtime and baseline is not None:
                os.utime(working, ns=(baseline.st_atime_ns, baseline.st_mtime_ns))
            return working

        first = stage(seed)
        if preserve_mtime:
            baseline = first.stat()
        other = switch_comp or comp
        original = render("original", first)
        render("seed", first, reference=original)
        render("repeat", first, reference=original, repeat=True)
        if copy_seed:
            # Save As must preserve all hits for a self-contained project.
            # Check the new path independently before testing its warm export.
            copied = root / "copy.ecproj"
            shutil.copy2(first, copied)
            if digest(copied) != original["project_digest"]:
                raise ValueError("seed copy differs from source")
            control = render("fresh_copy", copied)
            if control["project_digest"] != original["project_digest"]:
                raise ValueError("seed copy changed before fresh export")
            compare("fresh_copy", original, control)
            render("copy", copied, reference=control, repeat=True)
        second = stage(revision)
        fresh = render("fresh", second, selected=other)
        changed = sum(a != b for a, b in zip(original["pictures"], fresh["pictures"], strict=True))
        if not changed:
            raise ValueError("no visible picture edit in fresh exports")
        # Continuous bitrate AVC may replay only a complete history. The edit
        # must miss even when most inputs match. Its own repeat must hit.
        render("edit", second, selected=other, reference=fresh)
        render("repeat_edit", second, selected=other, reference=fresh, repeat=True)
        if undo_redo:
            # Both versions are warm even though the immediately prior key differs.
            render("undo", stage(seed), reference=original, repeat=True)
            render("redo", stage(revision), reference=fresh, repeat=True)
    report = dict(frames=frames, changed_frames=changed, rows=rows)
    if media_count:
        report["watched_media"] = media_count
    if switch_comp is not None:
        report["compositions"] = [comp, switch_comp]
    if preserve_mtime:
        report["preserve_mtime"] = True
    if same_path_edit:
        report["same_path_edit"] = True
    if undo_redo:
        report["undo_redo"] = True
    if identity_shadow:
        report["identity_shadow"] = counts
    if sealed_track_audit:
        report["sealed_track_audit"] = seals
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("seed", type=Path)
    parser.add_argument("revision", type=Path, nargs="?")
    parser.add_argument("--switch-comp", help="select another composition in the seed instead of a revision")
    parser.add_argument("--comp", default="Main")
    parser.add_argument("--size", type=int, nargs=2, required=True, metavar=("WIDTH", "HEIGHT"))
    parser.add_argument("--frames", type=int, required=True)
    parser.add_argument("--watch-media", type=Path, action="append", default=[], metavar="FILE",
                        help="include sealed track audit and require unchanged source bytes (repeatable)")
    parser.add_argument("--copy-seed", action="store_true",
                        help="audit identity and require full reuse after copying a self-contained seed to a new path")
    parser.add_argument("--identity-shadow", action="store_true",
                        help="audit project-byte predictions against fresh pictures and movie bytes")
    parser.add_argument("--sealed-track-audit", action="store_true",
                        help="include identity shadow and recheck prior silent movie bytes on disk")
    parser.add_argument("--same-path-edit", action="store_true",
                        help="overwrite a temporary self-contained project and include sealed track audit")
    parser.add_argument("--undo-redo", action="store_true",
                        help="include same-path edit and require full hits on restoring both versions")
    parser.add_argument("--preserve-mtime", action="store_true",
                        help="require equal-length revisions and keep the same temporary path and mtime")
    args = parser.parse_args()
    print(json.dumps(shadow(args.binary.resolve(strict=True), args.seed, args.revision,
                            args.comp, tuple(args.size), args.frames, copy_seed=args.copy_seed,
                            identity_shadow=args.identity_shadow, watch_media=args.watch_media,
                            sealed_track_audit=args.sealed_track_audit,
                            same_path_edit=args.same_path_edit, undo_redo=args.undo_redo,
                            preserve_mtime=args.preserve_mtime, switch_comp=args.switch_comp)))
