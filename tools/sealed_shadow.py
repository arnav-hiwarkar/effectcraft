"""Offline AVC shadow check. Supply a host JSON receipt and three closed MP4s.

Receipt fields are illustrated in test_sealed_shadow.py. Host assertions about
idle capacity, identity and bypass provenance require independent review.
Exit 0 means video parity only, 1 fails proof, 2 refuses admission.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


def receipt_object(pairs):
    # Never let a later assertion overwrite conflicting admission evidence.
    fields = {}
    for key, value in pairs:
        if key in fields:
            raise ValueError(f"duplicate receipt field: {key}")
        fields[key] = value
    return fields


def eligible(host):
    for key, value in (("idle", True), ("foreground", False), ("external_power", True)):
        if host.get(key) is not value:
            return False
    limits = {"spare_memory": 512 << 20, "spare_disk": 64 << 20,
              "generation": 0, "frames": 1}
    for key, minimum in limits.items():
        if type(host.get(key)) is not int or host[key] < minimum:
            return False
    return (type(host.get("current")) is int and host["generation"] == host["current"]
            and host.get("provider") == "software")


def verify_capture(path, capture):
    digest = hashlib.sha256()
    with path.open("rb") as movie:
        for chunk in iter(lambda: movie.read(1 << 20), b""):
            digest.update(chunk)
    if digest.hexdigest() != capture["sha256"]:
        raise ValueError(f"{path.name} changed since capture")


def run(*args):
    result = subprocess.run(args, capture_output=True, text=True, check=True, timeout=300)
    if result.stderr:
        raise ValueError(result.stderr[:500])
    return result.stdout


def inspect(path, count):
    # Compare video only. Audio and container offsets may change on a remix.
    path = str(path.resolve())
    probe = json.loads(run(
        "ffprobe", "-v", "error", "-select_streams", "v", "-show_entries",
        "stream=codec_name,width,height,pix_fmt,time_base,extradata_hash,color_range,"
        "color_space,color_transfer,color_primaries,sample_aspect_ratio,field_order:"
        "packet=pts,dts,duration,size,flags,data_hash", "-show_data_hash", "sha256",
        "-of", "json", path))
    stream, = probe["streams"]
    packets = probe["packets"]
    if (stream["codec_name"] != "h264" or not stream.get("extradata_hash")
            or len(packets) != count or "K" not in packets[0]["flags"]):
        raise ValueError("incomplete AVC track")
    for packet in packets:
        if not packet.get("data_hash") or int(packet["duration"]) <= 0:
            raise ValueError("missing packet evidence")
        int(packet["pts"])
        int(packet["dts"])

    raw = run("ffmpeg", "-v", "error", "-xerror", "-i", path, "-map", "0:v:0",
              "-fps_mode", "passthrough", "-f", "framehash", "-hash", "sha256", "-")
    frames = [line for line in raw.splitlines() if not line.startswith("#")]
    if len(frames) != count:
        raise ValueError("decoded frame count mismatch")
    return stream, frames, packets


def compare(reference, trial, label):
    for kind, left, right in zip(("frame", "packet"), reference[1:], trial[1:]):
        for ordinal, (a, b) in enumerate(zip(left, right)):
            if a != b:
                raise ValueError(f"{label} {kind} mismatch at ordinal {ordinal}")
    if reference[0] != trial[0]:
        raise ValueError(f"{label} description mismatch")


def audit(host, paths):
    if not eligible(host):
        return "ineligible"
    captures = [host[key] for key in ("donor", "fresh_a", "fresh_b")]
    if len({(p.stat().st_dev, p.stat().st_ino) for p in paths}) != 3:
        raise ValueError("aliased movie")
    attempts = [c["attempt"] for c in captures]
    if len(set(attempts)) != 3 or not all(isinstance(a, str) and a.strip() for a in attempts):
        raise ValueError("need distinct attempts")
    for capture in captures:
        generation = capture.get("generation")
        if type(generation) is not int or generation != host["generation"]:
            raise ValueError("unbound capture generation")
        for key in ("picture", "recipe", "provider_id", "sha256"):
            if not re.fullmatch("[0-9a-f]{64}", capture[key]):
                raise ValueError(f"invalid {key}")
    for control in captures[1:]:
        if control["bypass"] is not True:
            raise ValueError("unbound fresh control")
    for key in ("picture", "recipe", "provider_id"):
        if captures[1][key] != captures[2][key]:
            raise ValueError("control identity disagreement")
    for path, capture in zip(paths, captures):
        verify_capture(path, capture)
    reference = inspect(paths[1], host["frames"])
    compare(reference, inspect(paths[2], host["frames"]), "control")
    if any(captures[0][k] != captures[1][k] for k in ("picture", "recipe")):
        return "identity miss"
    if captures[0]["provider_id"] != captures[1]["provider_id"]:
        raise ValueError("provider mismatch")
    compare(reference, inspect(paths[0], host["frames"]), "donor")
    for path, capture in zip(paths, captures):
        verify_capture(path, capture)
    return "shadow match"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("receipt", "donor", "fresh_a", "fresh_b"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    try:
        snapshot = args.receipt.read_bytes()
        host = json.loads(snapshot, object_pairs_hook=receipt_object)
        verdict = audit(host, (args.donor, args.fresh_a, args.fresh_b))
        if args.receipt.read_bytes() != snapshot:
            raise ValueError("host receipt changed during audit")
    except (OSError, ValueError, TypeError, KeyError, AttributeError, subprocess.SubprocessError) as error:
        print(f"FAIL {error}")
        return 1
    print(verdict)
    return 0 if verdict == "shadow match" else 2


if __name__ == "__main__":
    raise SystemExit(main())
