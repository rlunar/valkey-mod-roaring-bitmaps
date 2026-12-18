# valkey-mod-roaring-bitmaps

Compressed [Roaring bitmaps](https://roaringbitmap.org) for [Valkey](https://valkey.io),
as a module written in Rust on the official Valkey Rust SDK,
[valkeymodule-rs](https://github.com/valkey-io/valkeymodule-rs).

> **Status: design phase.** There is no module code yet. Start with the
> [analysis](docs/ANALYSIS.md), the [design](docs/DESIGN.md) and the
> [architecture diagrams](docs/ARCHITECTURE.md). The M0 engine
> checks and interop fixtures are in [M0-RESULTS](docs/M0-RESULTS.md).
> Feedback is welcome in issues.

## Why

A Valkey bitmap is a string: one byte for every eight bits up to the highest
set bit. A single user ID near 2^31 costs 256 MB, and 64-bit IDs are out of
reach. Roaring bitmaps store sparse, clustered or dense integer sets in a
fraction of that space, and make counts and set operations much faster.

## What this module aims to be

- **Core-aligned.** `RB.SETBIT`, `RB.GETBIT`, `RB.BITCOUNT`, `RB.BITPOS` and
  `RB.BITOP` reply exactly like the core commands on a string holding the same
  bits. They follow the model of the proposed core type in
  [valkey-io/valkey#5344](https://github.com/valkey-io/valkey/pull/5344).
- **64-bit offsets** (0 to 2^63 − 1), for Snowflake IDs, timestamps and hashed
  IDs.
- **Portable import/export.** `RB.IMPORT` / `RB.EXPORT` use the
  [Roaring portable format](https://roaringbitmap.github.io/RoaringFormatSpec/),
  so the C, C++, Java, Go, Rust and Python libraries can read and write the
  bitmaps directly.
- **Available now** on Valkey 9.0 and later, with no core change. If a core
  bitmap type lands, data moves to it with `RB.EXPORT` → `BITIMPORT`.
- **Production-grade:** RDB/AOF persistence, replication, cluster with atomic
  slot migration, defrag, lazy free, exact memory accounting, and validated
  deserialization of every external payload.
- **Engine chosen by measurement.** Two engines sit behind one interface:
  [CRoaring](https://github.com/RoaringBitmap/CRoaring) in C (through
  [croaring-rs](https://crates.io/crates/croaring)) and
  [roaring-rs](https://crates.io/crates/roaring) in pure Rust. Both are
  benchmarked, and the default is the one with the best overall performance
  and memory usage ([DESIGN.md §16](docs/DESIGN.md#16-engine-bake-off)).

## Planned commands

| Command | Mirrors |
|---|---|
| `RB.SETBIT key offset 0\|1` | `SETBIT` |
| `RB.GETBIT key offset` | `GETBIT` |
| `RB.BITCOUNT key [start end [BYTE\|BIT]]` | `BITCOUNT` |
| `RB.BITPOS key 0\|1 [start [end [BYTE\|BIT]]]` | `BITPOS` |
| `RB.BITOP AND\|OR\|XOR\|NOT dest src [src ...]` | `BITOP` (sources may be roaring or string keys) |
| `RB.IMPORT key payload [FORMAT PORTABLE\|PORTABLE64] [LEN bytes]` | `BITIMPORT` (core proposal) |
| `RB.EXPORT key [FORMAT PORTABLE\|PORTABLE64]` | `BITEXPORT` (core proposal) |
| `RB.CONVERT key BITMAP\|STRING` | `BITCONVERT` (core proposal) |
| `RB.INFO key [field]` | none: introspection |

See [DESIGN.md §5](docs/DESIGN.md#5-commands) for exact semantics, and §5.2
for later extensions (`RB.BITFIELD`, rank/select, iteration, and operations
that return only a cardinality).

## Planned usage

Not implemented yet. This is the intended workflow:

```sh
cargo build --release
valkey-server --loadmodule ./target/release/librbitmap.so
```

```
> RB.SETBIT users:active 2147483647 1
(integer) 0
> RB.SETBIT users:active 9007199254740993 1     # 64-bit offset
(integer) 0
> RB.BITCOUNT users:active
(integer) 2
> TYPE users:active
rb-bitmap
```

## Roadmap

| Milestone | Scope |
|---|---|
| M0 | Design review. Early safety and allocator checks on both engines. Cross-language format fixtures. **Done** on x86_64 and aarch64 ([results](docs/M0-RESULTS.md)) |
| M1 | Module skeleton on both engines: data type and RDB, `RB.SETBIT`/`GETBIT`/`BITCOUNT`/`INFO`, CI |
| M2 | Core parity on both engines: ranges, `BITPOS`, `BITOP`, `IMPORT`/`EXPORT`/`CONVERT`, AOF, a differential test suite against strings. **Then the engine bake-off picks the default** |
| M3 | Hardening on the chosen engine: fuzzing, defrag, slot migration, forkless, published benchmarks |
| M4 | Extensions, migration helpers, v1.0 |

Details are in [DESIGN.md §18](docs/DESIGN.md#18-milestones).

## Related projects

- [valkey-io/valkey#5344](https://github.com/valkey-io/valkey/pull/5344): proposed native `bitmap` type in Valkey core (32-bit, CRoaring).
- [fjmaco/valkey-roaring](https://github.com/fjmaco/valkey-roaring): Rust module with a redis-roaring-compatible `R.*`/`R64.*` API.
- [aviggiano/redis-roaring](https://github.com/aviggiano/redis-roaring): the original C module for Redis.
- [valkey-io/valkey-bloom](https://github.com/valkey-io/valkey-bloom): reference Rust module on valkeymodule-rs.

How this project differs from each is covered in [ANALYSIS.md §3–4](docs/ANALYSIS.md#3-landscape-as-of-2026-12-18).

## License

[BSD-3-Clause](LICENSE), the same as Valkey and valkeymodule-rs.
