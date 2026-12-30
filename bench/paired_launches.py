"""Bind each synchronous export to its position before the census groups pairs."""
from itertools import count
import uuid


def new_attempt():
    return uuid.uuid4().hex


def record(export, attempt, scene):
    slots = count()

    def measure(plan, root, side):
        slot = next(slots)
        row = export(plan, root, side)
        row["launch"] = [attempt, scene, slot, side]
        return row

    return measure


def validate(rows, attempt, scene, pairs):
    # Arm order alone misses swaps or substitutions two pairs apart.
    if not isinstance(attempt, str) or not attempt or len(rows) != pairs:
        raise ValueError(f"{scene} missing attempt or incomplete pairs")
    for i, pair in enumerate(rows):
        order = ("plain", "base") if i % 2 else ("base", "plain")
        if tuple(pair) != order:
            raise ValueError(f"{scene} wrong arm order in pair {i}")
        for slot, (side, row) in enumerate(pair.items(), 2 * i):
            launch = row.get("launch")
            if launch != [attempt, scene, slot, side] or type(launch[2]) is not int:
                raise ValueError(f"{scene} missing, reordered or restarted launch at slot {slot}")
