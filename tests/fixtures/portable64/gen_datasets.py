#!/usr/bin/env python3
"""Write the PORTABLE64 fixture datasets as range files (stdlib only).

Each dataset is `datasets/<name>.ranges`: one inclusive range per line, `lo hi`,
or just `v` for a single value. Ranges are sorted, non-overlapping and
non-adjacent, so every producer builds exactly the same set with add-range
calls. Lines starting with `#` are comments. Output is deterministic.

Usage: gen_datasets.py [OUT_DIR]   (default: datasets/ next to this file)
"""

import os
import random
import sys

U32 = 1 << 32
MAX63 = (1 << 63) - 1


def normalize(values_or_ranges):
    """Sort and merge (lo, hi) pairs into canonical inclusive ranges."""
    out = []
    for lo, hi in sorted(values_or_ranges):
        if out and lo <= out[-1][1] + 1:
            out[-1] = (out[-1][0], max(out[-1][1], hi))
        else:
            out.append((lo, hi))
    return out


def points(vals):
    return normalize((v, v) for v in vals)


def snowflake(rng, n):
    # Twitter-style: 41-bit ms since 2010-11-04 epoch << 22 | 10-bit worker
    # << 12 | 12-bit sequence, over one hour starting 2026-12-18T00:00Z.
    epoch_ms = 1288834974657
    start_ms = 1797552000000 - epoch_ms
    ids = set()
    while len(ids) < n:
        t = start_ms + rng.randrange(3_600_000)
        ids.add((t << 22) | (rng.randrange(32) << 12) | rng.randrange(64))
    return points(ids)


def datasets():
    rng = random.Random(20261218)
    d = {}
    d["empty"] = []
    d["zero"] = [(0, 0)]
    d["max63"] = [(MAX63, MAX63)]
    d["u32-boundary"] = [(U32 - 2, U32 + 1)]
    d["arrays-sparse"] = points(rng.randrange(U32) for _ in range(1000))
    # ~6500 random values in one chunk: a bitset container (more than 4096
    # values, and too fragmented for runs to win).
    d["bitset-dense"] = points((7 << 16) + v for v in range(1 << 16) if rng.random() < 0.1)
    base = 1 << 40
    runs, pos = [], base
    for _ in range(100):
        pos += rng.randrange(1, 20000)
        length = rng.randrange(1, 3000)
        runs.append((pos, pos + length - 1))
        pos += length
    d["runs"] = normalize(runs)
    d["full-chunk"] = [(base, base + 0xFFFF)]
    mixed = []
    for i in range(20):
        hi = (i * 0x0123_4567) & 0x7FFF_FFFF
        b = hi << 32
        kind = i % 3
        if kind == 0 or (kind == 1 and i not in (1, 10)):
            mixed += [(b + rng.randrange(U32),) * 2 for _ in range(50)]
        elif kind == 1:
            c = b + (rng.randrange(1 << 16) << 16)
            mixed += [(c + v, c + v) for v in range(1 << 16) if rng.random() < 0.08]
        else:
            s = b + rng.randrange(U32 - 100_000)
            mixed.append((s, s + rng.randrange(1, 100_000)))
    d["multi-bucket"] = normalize(mixed)
    d["snowflake-2k"] = snowflake(rng, 2_000)
    d["random63-1k"] = points(rng.randrange(MAX63 + 1) for _ in range(1000))
    return d


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "datasets")
    os.makedirs(out, exist_ok=True)
    for name, ranges in datasets().items():
        with open(os.path.join(out, f"{name}.ranges"), "w") as f:
            f.write(f"# {name}: {sum(h - l + 1 for l, h in ranges)} values, {len(ranges)} ranges\n")
            for lo, hi in ranges:
                f.write(f"{lo}\n" if lo == hi else f"{lo} {hi}\n")
        print(f"{name}: {len(ranges)} ranges")


if __name__ == "__main__":
    main()
