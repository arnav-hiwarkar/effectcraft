import pathlib
import struct
import tempfile
import unittest

import census


def box(kind, *parts):
    body = b"".join(parts)
    return struct.pack(">I", len(body) + 8) + kind + body


def rows(kind, fmt, values):
    return box(kind, bytes(4), struct.pack(">I", len(values)), *(struct.pack(fmt, *v) for v in values))


SEI, IDR, TRAILING = (struct.pack(">I", len(n)) + n for n in (b"\x06\x05\x01\x80", b"\x65\x80\x7f", b"\x41\x80\x7f"))


def movie(units, edits=(), offsets=None, matrix=1):
    colour = box(b"colr", b"nclx", struct.pack(">HHHB", 1, 1, matrix, 0))
    entry = box(b"avc1", bytes(24), struct.pack(">HH", 64, 48), bytes(50), colour)
    count = len(units)

    def moov(at):
        table = [
            box(b"stsd", bytes(4), struct.pack(">I", 1), entry),
            rows(b"stts", ">II", [(count, 1)]),
            rows(b"stss", ">I", [(1,)]),
            rows(b"stsc", ">III", [(1, count, 1)]),
            box(b"stsz", bytes(4), struct.pack(">II", 0, count), *(struct.pack(">I", len(u)) for u in units)),
            rows(b"stco", ">I", [(at,)]),
        ]
        if offsets:
            table.append(rows(b"ctts", ">Ii", [(1, o) for o in offsets]))
        media = box(b"mdia", box(b"hdlr", bytes(8), b"vide"), box(b"minf", box(b"stbl", *table)))
        listed = [box(b"edts", rows(b"elst", ">IiI", edits))] if edits else []
        return box(b"moov", box(b"trak", *listed, media))

    return moov(len(moov(0)) + 8) + box(b"mdat", *units)


class Census(unittest.TestCase):
    def reasons(self, *args, **kwargs):
        with tempfile.TemporaryDirectory() as root:
            path = pathlib.Path(root, "clip.mp4")
            path.write_bytes(movie(*args, **kwargs))
            return set(census.inspect(path)["reasons"])

    def test_leading_metadata_and_an_identity_edit_do_not_block(self):
        self.assertEqual(self.reasons([SEI + IDR, TRAILING], edits=[(2, 0, 65536)]), set())

    def test_every_blocker_is_reported_not_just_the_first(self):
        found = self.reasons([SEI + IDR, TRAILING + TRAILING, IDR], edits=[(2, 1, 65536)], offsets=[1, 2, 0], matrix=6)
        self.assertEqual(found, {"edit_list", "reordered", "colour_other", "au_multi_slice", "au_nal_type_5"})

    def test_hostile_tables_raise_instead_of_allocating(self):
        data = movie([IDR])
        at = data.index(b"stts") + 8
        with tempfile.TemporaryDirectory() as root:
            path = pathlib.Path(root, "clip.mp4")
            for bad in (data[:at] + b"\xff" * 4 + data[at + 4:], data[: len(data) // 2]):
                path.write_bytes(bad)
                with self.assertRaises((ValueError, KeyError, struct.error)):
                    census.inspect(path)


if __name__ == "__main__":
    unittest.main()
