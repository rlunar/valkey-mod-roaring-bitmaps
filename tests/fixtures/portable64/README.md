# PORTABLE64 interop fixtures (M0 S2)

Payloads in the 64-bit portable Roaring format
([RoaringFormatSpec](https://github.com/RoaringBitmap/RoaringFormatSpec#extension-for-64-bit-implementations)),
written by independent implementations from the same datasets. `RB.IMPORT ...
FORMAT PORTABLE64` must accept every file, and `RB.EXPORT ... FORMAT
PORTABLE64` output must be readable by every reader below.

```
gen_datasets.py          deterministic dataset generator (stdlib Python)
datasets/<name>.ranges   ground truth: one inclusive range "lo hi" (or one value) per line
bin/<name>.<producer>.bin
producers/               Python and Java producers/readers. The Rust ones are in
                         spikes/s1-engines/examples/s2_fixtures.rs
```

| Producer | Library | Type |
|---|---|---|
| `croaring` | croaring-rs 2.9.0 (CRoaring 5.6.1) | `Bitmap64` (ART) |
| `roaring-rs` | roaring 0.12.0 | `RoaringTreemap` |
| `pyroaring` | pyroaring 1.2.0 (CRoaring) | `BitMap64` |
| `java-navigablemap` | RoaringBitmap 1.6.32 | `Roaring64NavigableMap.serializePortable` |
| `java-art` | RoaringBitmap 1.6.32 | `Roaring64Bitmap.serializePortable` |

Every producer builds the set with per-range or per-value adds, then
run-optimizes, then serializes.

| Dataset | Values | What it covers |
|---|---|---|
| `empty` | 0 | 8-byte payload, zero buckets |
| `zero` | 1 | offset 0 |
| `max63` | 1 | offset 2^63 − 1, the module's maximum |
| `u32-boundary` | 4 | 2^32 − 2 … 2^32 + 1, two buckets |
| `arrays-sparse` | 1,000 | random below 2^32, array containers |
| `bitset-dense` | 6,521 | one bitset container |
| `runs` | 159,708 | 100 runs above 2^40, run containers |
| `full-chunk` | 65,536 | one full container (a single run) |
| `multi-bucket` | 216,048 | 20 buckets mixing arrays, bitsets and runs |
| `snowflake-2k` | 2,000 | Snowflake-style IDs over one hour |
| `random63-1k` | 1,000 | uniform below 2^63, one bucket per value |

Result (2026-12-18): **all five producers write byte-identical payloads for
every dataset, and every reader decodes every file to the dataset**
(croaring and roaring-rs through the validated pipeline, pyroaring, both Java
types). Identical files are stored once by git.

Regenerate and verify, from the repository root:

```sh
F=tests/fixtures/portable64
python3 $F/gen_datasets.py
(cd spikes/s1-engines && cargo run --release --features engine-croaring,engine-roaring --example s2_fixtures -- write ../../$F)
python3 $F/producers/pyroaring_fixtures.py write $F            # pip install pyroaring==1.2.0
java -cp RoaringBitmap-1.6.32.jar $F/producers/JavaFixtures.java write $F
# then "verify" with each of the three
```
