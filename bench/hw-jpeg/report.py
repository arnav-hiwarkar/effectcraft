"""Summarise paired EffectCraft verification lines, never count CPU fallback as HW."""
import re
import sys
from collections import defaultdict
from statistics import median

LINE = re.compile(r"nvjpeg cold=(true|false) width=(\d+) height=(\d+) "
                  r"hw_ns=(\d+) cpu_ns=(\d+) same=(true|false)")


def report(lines):
    pairs = defaultdict(list)
    for line in lines:
        if not line.startswith("nvjpeg "):
            continue
        match = LINE.fullmatch(line.strip())
        if not match:
            raise ValueError("incomplete nvjpeg measurement")
        cold, w, h, hw, cpu, same = match.groups()
        if min(map(int, (w, h, hw, cpu))) <= 0:
            raise ValueError("invalid dimensions or elapsed time")
        key = ("cold" if cold == "true" else "warm", int(w), int(h))
        pairs[key].append((int(hw) / int(cpu), same == "true"))
    if not pairs:
        yield "UNMEASURED (no completed HW pairs)"
    for (regime, w, h), rows in sorted(pairs.items()):
        ratio = median(r for r, _ in rows)
        verdict = ("KILL parity" if not all(ok for _, ok in rows) else
                   "KILL latency" if ratio >= 1 else
                   "insufficient pairs" if len(rows) < 7 else "candidate")
        yield f"{regime} {w}x{h} n={len(rows)} HW/CPU={ratio:.6g} {verdict}"


if __name__ == "__main__":
    for result in report(sys.stdin):
        print(result)
