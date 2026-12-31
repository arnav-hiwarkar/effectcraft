#!/usr/bin/env python3
"""Why would opt-in hardware decode decline this footage?

Mirrors the static container and access-unit checks in
crates/media/src/craft_source/hardware.rs (Format::admit, regular, picture).
It is a diagnostic model: it reports EVERY failing check per file, whereas
the engine stops at the first, and it opens no device. Parameter-set checks
beyond profile and entry type are not modelled, so "clear" is an upper bound.
Input files are untrusted: every read is bounds checked and size limited.
"""
import argparse
import collections
import json
import pathlib
import struct
import sys

CONTAINERS = {b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts"}
MAX_MOOV = 64 << 20
MAX_SAMPLES = 1_000_000


def boxes(data, start, end):
    while start < end:
        if end - start < 8:
            raise ValueError("truncated box")
        size, kind, head = int.from_bytes(data[start:start + 4], "big"), data[start + 4:start + 8], 8
        if size == 1:
            size, head = int.from_bytes(data[start + 8:start + 16], "big"), 16
        elif size == 0:
            size = end - start
        if size < head or size > end - start:
            raise ValueError("bad box size")
        yield kind, start + head, start + size
        start += size


def tree(data, start, end, out):
    for kind, a, b in boxes(data, start, end):
        if kind in CONTAINERS:
            node = {}
            out.setdefault(kind, []).append(node)
            tree(data, a, b, node)
        else:
            out.setdefault(kind, data[a:b])
    return out


def load_moov(handle, length):
    at, fragmented, moov = 0, False, None
    while at + 8 <= length:
        handle.seek(at)
        head = handle.read(16)
        size, kind, skip = int.from_bytes(head[:4], "big"), head[4:8], 8
        if size == 1:
            size, skip = int.from_bytes(head[8:16], "big"), 16
        elif size == 0:
            size = length - at
        if size < skip or size > length - at:
            break
        fragmented |= kind == b"moof"
        if kind == b"moov":
            if size > MAX_MOOV:
                raise ValueError("oversized moov")
            handle.seek(at + skip)
            moov = handle.read(size - skip)
        at += size
    if moov is None:
        raise ValueError("no moov")
    return moov, fragmented


def table(box, fmt):
    count, = struct.unpack_from(">I", box, 4)
    if count > MAX_SAMPLES or count * struct.calcsize(fmt) > len(box) - 8:
        raise ValueError("bad table")
    return [struct.unpack_from(fmt, box, 8 + i * struct.calcsize(fmt)) for i in range(count)]


def expand(rows):
    out = []
    for count, value in rows:
        if count > MAX_SAMPLES - len(out):
            raise ValueError("too many samples")
        out += [value] * count
    return out


def samples(stbl):
    """(offset, size) for each sample, plus durations, composition offsets, sync."""
    fixed, count = struct.unpack_from(">II", stbl[b"stsz"], 4)
    if count > MAX_SAMPLES or (not fixed and count * 4 > len(stbl[b"stsz"]) - 12):
        raise ValueError("bad stsz")
    sizes = [fixed] * count if fixed else list(struct.unpack_from(f">{count}I", stbl[b"stsz"], 12))
    chunks = [c for c, in table(stbl[b"co64"], ">Q")] if b"co64" in stbl else [c for c, in table(stbl[b"stco"], ">I")]
    runs, at, spans = table(stbl[b"stsc"], ">III"), 0, []
    for i, (first, per, _) in enumerate(runs):
        last = runs[i + 1][0] if i + 1 < len(runs) else len(chunks) + 1
        for chunk in chunks[first - 1:last - 1]:
            for size in sizes[at:at + per]:
                spans.append((chunk, size))
                chunk += size
            at += per
    if len(spans) != count:
        raise ValueError("sample map mismatch")
    offsets = expand(table(stbl[b"ctts"], ">Ii")) if b"ctts" in stbl else [0] * count
    sync = {n - 1 for n, in table(stbl[b"stss"], ">I")} if b"stss" in stbl else set(range(count))
    return spans, expand(table(stbl[b"stts"], ">II")), offsets, sync


def access_unit(codec, data, sync):
    """None when hardware.rs picture() accepts, else the refusing check."""
    at, seen = 0, False
    for _ in range(32):
        if at == len(data):
            return None if seen else "no_picture"
        size = int.from_bytes(data[at:at + 4], "big")
        nal = data[at + 4:at + 4 + size]
        at += 4 + size
        if at > len(data) or len(nal) < 3 or nal[0] & 0x80 or b"\0\0\1" in nal:
            return "malformed_nal"
        if codec == "avc":
            kind = nal[0] & 31
            delimiter, sei, first = kind == 9, kind == 6, nal[1]
            good = kind == 5 and nal[0] & 0x60 if sync else kind == 1
        else:
            if nal[0] & 1 or nal[1] != 1:
                return "hevc_layer"
            kind = nal[0] >> 1
            delimiter, sei, first = kind == 35, kind == 39, nal[2]
            good = kind in (19, 20) if sync else kind in (0, 1)
        if (delimiter or sei) and not seen:
            continue
        if not good:
            return f"nal_type_{kind}"
        if seen or not first & 0x80:
            return "multi_slice"
        seen = True
    return "too_many_nals"


def inspect(path):
    with open(path, "rb") as handle:
        length = handle.seek(0, 2)
        moov, fragmented = load_moov(handle, length)
        root = tree(moov, 0, len(moov), {})
        trak = next(t for t in root.get(b"trak", []) if t[b"mdia"][0][b"hdlr"][8:12] == b"vide")
        media = trak[b"mdia"][0]
        stbl = media[b"minf"][0][b"stbl"][0]
        entries = list(boxes(stbl[b"stsd"], 8, len(stbl[b"stsd"])))
        kind, a, b = entries[0]
        codec = {b"avc1": "avc", b"hvc1": "hevc"}.get(kind)
        reasons = collections.Counter()
        if fragmented:
            reasons["fragmented"] = 1
        if len(entries) != 1:
            reasons["sample_entries"] = 1
        if codec is None:
            reasons["codec_" + kind.decode("latin1")] = 1
            return {"samples": None, "reasons": dict(reasons)}
        width, height = struct.unpack_from(">HH", stbl[b"stsd"], a + 24)
        if width > 4096 or height > 2160 or (width | height) & 1:
            reasons["dimensions"] = 1
        extra = {k: stbl[b"stsd"][x:y] for k, x, y in boxes(stbl[b"stsd"], a + 78, b)}
        colour = extra.get(b"colr", b"")
        if colour[:4] != b"nclx" or colour[4:11] != bytes([0, 1, 0, 1, 0, 1, 0]):
            reasons["colour_untagged" if not colour else "colour_other"] = 1
        listed = edits(trak)
        if listed and not (len(listed) == 1 and listed[0][0] and listed[0][1:] == (0, 65536)):
            reasons["edit_list"] = 1
        spans, durations, offsets, sync = samples(stbl)
        if any(offsets):
            reasons["reordered"] = 1
        if len(set(durations)) != 1:
            reasons["variable_duration"] = 1
        if not spans or 0 not in sync:
            reasons["no_leading_sync"] = 1
        bad = collections.Counter()
        for i, (at, size) in enumerate(spans):
            if size > 16 << 20:
                bad["oversized_sample"] += 1
                continue
            handle.seek(at)
            why = access_unit(codec, handle.read(size), i in sync)
            if why:
                bad["au_" + why] += 1
        reasons.update(bad)
    return {"codec": codec, "samples": len(spans), "reasons": dict(reasons)}


def edits(trak):
    if b"edts" not in trak or b"elst" not in trak[b"edts"][0]:
        return []
    box = trak[b"edts"][0][b"elst"]
    return table(box, ">QqI" if box[0] else ">IiI")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("media", nargs="+", type=pathlib.Path)
    args = parser.parse_args()
    total, clear, unread, reasons = 0, 0, 0, collections.Counter()
    for path in args.media:
        try:
            row = inspect(path)
        except (OSError, ValueError, KeyError, IndexError, StopIteration, struct.error) as error:
            unread += 1
            print(json.dumps({"file": path.name, "unreadable": repr(error)}))
            continue
        total += 1
        clear += not row["reasons"]
        reasons.update(row["reasons"].keys())
        print(json.dumps({"file": path.name, **row}))
    print(json.dumps({"files": total, "clear": clear, "unreadable": unread, "files_blocked_by": dict(reasons.most_common())}))
    return bool(unread)


if __name__ == "__main__":
    sys.exit(main())
