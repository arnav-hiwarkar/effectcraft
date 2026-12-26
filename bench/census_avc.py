"""Evidence for the keyint-adjusted AVC census. Only for the pinned software encoder."""
import re
from fractions import Fraction
from pathlib import Path

from movie_gate import probe, require
from repeat import sha


VARIANT = "394954b181 + AVC keyint forwarding only"
PINS = dict(
    BASE="394954b1812fbcb63c06ed9d2153716b1a4284bc",
    HEAD_REV="a6887eef57bf3ebf9c840338127b05c949f967e0",
    HARNESS="486c019cdd8cf24e9835091876913c64e688c9b6",
    LIB_REV="a754ce614e68eaa6f767c8ede383085666f89264",
    PATCH="87dacba88e7f07c35005985f0459eb9e84a2dd470bd5890ad49f4f4f7376150c",
    BASE_KEYINT_PATCH="48764b68b8ce2731d97b74611fffb2b9907efb839bd0fa12d11480713549e3bc",
    BASE_KEYINT_ENCODER="4cd15648e8357dc03e9029f2e3b6c5fc05c9e0ffe85fbb39f78c6176ebdd6f7d",
)


def lineage(manifest, dist):
    require(all(manifest[k] == v for k, v in PINS.items()), "unexpected census source pins")
    delta = PINS["BASE_KEYINT_PATCH"]
    require(sha(Path(__file__).with_name("base-keyint.patch")) == delta
            and sha(dist / "base.keyint.patch") == delta, "wrong AVC adjustment")
    require((dist / "base.encoder").read_text().strip() == PINS["BASE_KEYINT_ENCODER"],
            "wrong adjusted encoder source")
    trees = {}
    for side in ("base", "head"):
        parent, compiled = [(dist / f"{side}.{suffix}-tree").read_text().strip()
                            for suffix in ("parent", "compiled")]
        require(all(re.fullmatch("[0-9a-f]{40}", t) for t in (parent, compiled)), "invalid tree")
        require((compiled != parent) == (side == "base"), f"{side} unexpected source adjustment")
        trees[side] = dict(parent_tree=parent, compiled_tree=compiled)
    return dict(baseline=VARIANT, trees=trees)


def first_options(movie, packet):
    # The pinned encoder prefixes the first MP4 access unit with one length-prefixed
    # user_data_unregistered SEI. Its UUID and printable options need no RBSP escapes.
    pos, size = int(packet["pos"]), int(packet["size"])
    require(pos >= 0 and size >= 4 and packet["pts"] == 0, "invalid first AVC sample")
    with movie.open("rb") as source:
        source.seek(pos)
        length = int.from_bytes(source.read(4), "big")
        require(0 < length <= min(size - 4, 4096), "invalid encoder SEI length")
        nal = source.read(length)
    require(len(nal) == length and nal.startswith(b"\x06\x05") and nal.endswith(b"\x80"),
            "missing encoder SEI")
    i, n = 2, 0
    while i < len(nal) - 1 and nal[i] == 255:
        n += 255
        i += 1
    require(i < len(nal) - 1 and n + nal[i] == len(nal) - i - 2, "invalid SEI payload size")
    payload = nal[i + 1:-1]
    require(payload[:16] == bytes.fromhex("7a3c1f52d40b4e8e9d612fc49305b71a"), "unknown AVC encoder")
    writer, marker, options = payload[16:].decode("ascii").partition(" - clean-room H.264 encoder - options: ")
    require(marker and writer.startswith("craft-h264enc ") and options.isprintable(), "missing encoder options")
    intervals = [s for s in options.split() if s.startswith("keyint=")]
    require(len(intervals) == 1 and re.fullmatch("keyint=[1-9][0-9]*", intervals[0]), "ambiguous AVC interval")
    return options, int(intervals[0].split("=")[1])


def avc_evidence(movie, plan, receipt):
    """Keep the observed flags even when the interval or a later independent seek fails."""
    opts = plan["opts"]
    require(opts.count("--keyint") == 1, "missing or ambiguous keyint request")
    requested = int(opts[opts.index("--keyint") + 1])
    count = plan["frames"]
    require(0 < requested < count, "plan cannot guarantee a later sync frame")
    info = probe(movie, "-select_streams", "v:0", "-show_streams", "-show_packets",
                 "-show_entries", "stream=time_base,nal_length_size:packet=pts,flags,pos,size")
    stream, = info["streams"]
    packets = info["packets"]
    require(len(packets) == count and int(stream["nal_length_size"]) == 4, "unexpected AVC packet layout")
    scale = Fraction(stream["time_base"]) * Fraction(plan["fps"])
    indices = [p["pts"] * scale for p in packets]
    require(sorted(indices) == list(range(count)), "invalid AVC packet timeline")
    sync = sorted(int(i) for i, p in zip(indices, packets) if "K" in p["flags"])
    frames = probe(movie, "-select_streams", "v:0", "-show_frames",
                   "-show_entries", "frame=pts,key_frame")["frames"]
    require([f["pts"] * scale for f in frames] == list(range(count)), "invalid AVC frame timeline")
    decoded = [i for i, f in enumerate(frames) if f["key_frame"]]
    receipt.update(requested_keyint=requested, packet_sync=sync, decoded_sync=decoded)
    options, actual = first_options(movie, packets[0])
    receipt.update(options=options, effective_keyint=actual)
    require(actual == requested, f"encoder keyint {actual} differs from requested {requested}")
    require(sync == decoded, "packet sync and decoded keyframe positions differ")
    require(decoded and decoded[0] == 0, "initial sync missing")
    require(len(decoded) > 1, "noninitial sync missing")
    # The independently pinned decode helper seeks to this key and checks the full suffix.
    receipt["seek_target"] = min(decoded[1:], key=lambda i: abs(2 * i - count))
    # Scene cuts may reset the interval early. Include the final partial GOP.
    receipt["max_gop"] = max(b - a for a, b in zip(decoded, decoded[1:] + [count]))
    require(receipt["max_gop"] <= requested, "AVC group exceeds the requested maximum")
