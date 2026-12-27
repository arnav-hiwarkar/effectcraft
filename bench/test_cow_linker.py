"""Byte-level adversarial checks for the offline delivery probe."""
import errno
from io import BytesIO
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch as mock

from cow_linker import BLOCK, WINDOW, patch, probe, shifted_bytes


class CowTest(unittest.TestCase):
    def test_resumes_after_dirty_run_and_truncates_stale_tail(self):
        original = b"a" * (2 * WINDOW + BLOCK)
        changed = bytearray(original[:-37])
        changed[BLOCK - 1:BLOCK + 1] = b"bc"
        changed[WINDOW + BLOCK] = 0
        out = BytesIO(original)
        stats = patch(out, BytesIO(changed), out)
        self.assertEqual(out.getvalue(), changed)
        self.assertEqual(stats["dirty"], 3 * BLOCK)
        self.assertEqual(stats["runs"], 2)

    def test_offset_shift_and_growth(self):
        old = bytes(range(251)) * BLOCK
        for new in (b"x" + old, old + b"x", b"", old):
            with self.subTest(size=len(new)):
                out = BytesIO(old)
                stats = patch(out, BytesIO(new), out)
                self.assertEqual(out.getvalue(), new)
                if new.startswith(b"x"):
                    self.assertEqual(stats["reusable"], 0)
                elif new == old:
                    self.assertEqual(stats["dirty"], 0)

    def test_shift_diagnostic_excludes_blocks_already_reusable(self):
        old = bytes(range(251)) * (WINDOW // 251 + BLOCK)
        new = old[:BLOCK] + b"x" + old[BLOCK:]
        # First block stays put, the next straddles the insertion.
        self.assertEqual(shifted_bytes(BytesIO(old), BytesIO(new), 1),
                         (len(new) // BLOCK - 2) * BLOCK)
        self.assertEqual(shifted_bytes(BytesIO(new), BytesIO(old), -1),
                         (len(old) // BLOCK - 1) * BLOCK)

    def test_replaced_prior_cannot_supply_diagnostics_for_an_older_clone(self):
        def replace_after_clone(previous, target):
            shutil.copyfile(previous, target)
            replacement = previous.with_name("replacement")
            replacement.write_bytes(b"b" * BLOCK)
            replacement.replace(previous)
            return "simulated"

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            old, new = root / "old", root / "new"
            old.write_bytes(b"a" * BLOCK)
            new.write_bytes(b"x" + old.read_bytes())
            with mock("cow_linker.clone", replace_after_clone):
                with self.assertRaisesRegex(ValueError, "input changed"):
                    probe(old, new, root)

    def test_verification_checks_extra_tail_even_without_displacement(self):
        for delta in (0, 1):
            with self.subTest(delta=delta), self.assertRaisesRegex(ValueError, "delivery differs"):
                shifted_bytes(BytesIO(b"a" * WINDOW), BytesIO(b"a" * WINDOW),
                              delta, BytesIO(b"a" * WINDOW + b"x"))

    def test_clone_and_partial_failure_have_distinct_receipts(self):
        def snapshot(previous, target):
            shutil.copyfile(previous, target)
            return "simulated"

        def denied(previous, target):
            target.write_bytes(b"partial")
            raise OSError(errno.EPERM, "denied")

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            old, new = root / "old", root / "new"
            old.write_bytes(b"a" * WINDOW)
            new.write_bytes(b"b" + b"a" * (WINDOW - 1))
            with mock("cow_linker.clone", snapshot):
                cloned = probe(old, new, root)
            with mock("cow_linker.clone", denied):
                copied = probe(old, new, root)
            self.assertEqual(copied["clone_errno"], errno.EPERM)
            self.assertEqual(copied["written"], new.stat().st_size)
            self.assertEqual(cloned["written"], BLOCK)
            self.assertEqual(cloned["reusable"], copied["reusable"])
            self.assertEqual(old.read_bytes(), b"a" * WINDOW)
            self.assertEqual(set(root.iterdir()), {old, new})
