#!/usr/bin/env python3
"""PORTABLE64 fixtures: pyroaring (BitMap64, CRoaring's roaring64) producer and reader.

  write  DIR   build DIR/datasets/*.ranges, run-optimize, write DIR/bin/<dataset>.pyroaring.bin
  verify DIR   decode every DIR/bin/*.bin and compare with its dataset

Requires: pip install pyroaring (>= 1.0, for BitMap64).
"""

import glob
import os
import sys

from pyroaring import BitMap64, __version__


def load(path):
    b = BitMap64()
    with open(path) as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            t = [int(x) for x in line.split()]
            b.add_range(t[0], (t[1] if len(t) > 1 else t[0]) + 1)
    return b


def datasets(d):
    return {os.path.basename(p)[: -len(".ranges")]: p for p in glob.glob(os.path.join(d, "datasets", "*.ranges"))}


def write(d):
    os.makedirs(os.path.join(d, "bin"), exist_ok=True)
    for name, p in sorted(datasets(d).items()):
        b = load(p)
        b.run_optimize()
        data = b.serialize()
        with open(os.path.join(d, "bin", f"{name}.pyroaring.bin"), "wb") as f:
            f.write(data)
        print(f"{name}: pyroaring {len(data)} bytes")


def verify(d):
    sets = {n: load(p) for n, p in datasets(d).items()}
    ok = True
    for p in sorted(glob.glob(os.path.join(d, "bin", "*.bin"))):
        fname = os.path.basename(p)
        dataset = fname.split(".")[0]
        with open(p, "rb") as f:
            data = f.read()
        try:
            got = BitMap64.deserialize(data)
        except Exception as e:  # noqa: BLE001 - report any reader failure
            ok = False
            print(f"FAIL pyroaring <- {fname}: {e}")
            continue
        if got != sets[dataset]:
            ok = False
            print(f"FAIL pyroaring <- {fname}: {len(got)} values, want {len(sets[dataset])}")
    print(f"pyroaring {__version__} verify: {'all OK' if ok else 'FAILURES'}")
    return ok


if __name__ == "__main__":
    mode, d = sys.argv[1], sys.argv[2]
    if mode == "write":
        write(d)
    else:
        sys.exit(0 if verify(d) else 1)
