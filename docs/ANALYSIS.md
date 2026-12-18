# Analysis: Roaring Bitmaps for Valkey as a Rust Module

Status: draft for review · Last updated: 2026-12-18

This document covers the problem, the existing alternatives, the requirements,
and the technical constraints behind the design in [DESIGN.md](DESIGN.md).

## 1. Problem

A Valkey bitmap is a string. Bit `i` lives in byte `i / 8`, so a bitmap costs
one byte for every eight bits up to its highest set bit, however few bits are
set:

| Data | String bitmap | Notes |
|---|---:|---|
| One user ID near 2^31 | 256 MB | The example from valkey-io/valkey#1480 |
| 100,000 random 32-bit IDs | 512 MB | Roaring: about 0.75 MB (see core PR benchmarks) |
| 0.01% of 100M IDs | 12 MB | Roaring: about 36 KB |
| Any 64-bit ID (Snowflake IDs, timestamps) | Not possible | Strings max out at `proto-max-bulk-len` (512 MB = 2^32 bits) |

Sparse, clustered and skewed integer sets are common: user and device IDs,
hashed IDs, audience segments, inverted-index posting lists, time buckets. A
[Roaring bitmap](https://roaringbitmap.org) stores them in a fraction of the
space and makes `BITCOUNT` and `BITOP` far faster. It is the compressed bitmap
used by Lucene, Spark, Druid, ClickHouse and many other systems.

## 2. Roaring bitmaps in brief

The value space is split into chunks of 2^16 values, keyed by the high bits.
Each non-empty chunk is stored in whichever container is smallest:

| Container | Holds | Size | Best for |
|---|---|---|---|
| Array | sorted 16-bit values | 2 B per value, at most 4,096 values | sparse chunks |
| Bitset | 2^16 bits | 8 KB, always | dense chunks |
| Run | (start, length) pairs | 4 B per run | consecutive values |

64-bit variants either keep a map from the high 32 bits to a 32-bit bitmap (a
"treemap", such as roaring-rs `RoaringTreemap` or Java
`Roaring64NavigableMap`), or index 48-bit chunk keys in a radix tree (CRoaring
`roaring64`, an adaptive radix tree).

The [Roaring format spec](https://roaringbitmap.github.io/RoaringFormatSpec/)
defines a portable serialization, which the C/C++, Java, Go, Rust and Python
libraries all read and write, plus a 64-bit extension. Because of it, a bitmap
can move between Valkey and application code with no conversion to integer
arrays.

## 3. Landscape (as of 2026-12-18)

| | Valkey strings (today) | Valkey core PR [#5344](https://github.com/valkey-io/valkey/pull/5344) | Redis 8.12 native | [redis-roaring](https://github.com/aviggiano/redis-roaring) | [fjmaco/valkey-roaring](https://github.com/fjmaco/valkey-roaring) |
|---|---|---|---|---|---|
| Form | built-in | built-in type `bitmap` (proposal) | built-in type `bitmap` | C module | Rust module |
| Engine | byte array | CRoaring, vendored | CRoaring `roaring64` | CRoaring | roaring-rs |
| Value range | 2^32 bits (`proto-max-bulk-len`) | 32-bit | 64-bit | 32-bit (`R.*`) and 64-bit (`R64.*`) | 32-bit and 64-bit |
| Commands | `SETBIT`, `GETBIT`, `BITCOUNT`, `BITPOS`, `BITOP`, `BITFIELD` | the same bit commands work on both types, plus `BITCONVERT`, `BITIMPORT`, `BITEXPORT` | bit commands, plus a config that makes bit writes create bitmaps | `R.*` set-style API | 51 `R.*`/`R64.*` commands compatible with redis-roaring, plus `R.EXPORT`/`R.IMPORT` |
| Semantics | reference | identical to strings holding the same bytes | identical to strings | its own | redis-roaring's |
| Portable import/export | n/a | yes, 32-bit | no | no | yes |
| Status | shipped | open, active (major decision pending on #1480) | shipped | maintenance mode | active, single maintainer |
| License | BSD-3 | BSD-3 | RSALv2/SSPL/AGPL | MIT | MIT |

Notes:

- **Core PR #5344** (by Daniel Lemire, the author of Roaring) is the likely
  long-term answer for 32-bit bitmaps on Valkey. It has not been accepted yet.
  Its maintainers' open questions are whether to add a new type or encode
  roaring inside strings, whether it belongs in core, and whether to support
  64-bit offsets (its section 10.4). Even if it is merged, it ships only in a
  future release (RDB 82 is mapped to "9.3" as a placeholder). Users on
  released Valkey (up to 9.2) won't get it.
- **Users have asked for 64-bit** on #1480, for Snowflake IDs and int64
  timestamps. The core PR is 32-bit only.
- **fjmaco/valkey-roaring** already offers a redis-roaring-compatible Rust
  module. Building a second one would add nothing new.

## 4. Positioning

**Core-aligned, with 64-bit.** This module copies the user-facing model of the
core proposal: the semantics of the bit commands, a `len` that matches the
equivalent string's length, explicit conversion, and import/export in the
portable format. It extends the value range to 64 bits and ships as a module
that runs on Valkey 9.0 and later.

What this offers over the alternatives:

1. **Available now** on released Valkey (9.0–9.2), with no core change.
2. **Users learn one model.** `RB.BITCOUNT` on a roaring key returns exactly
   what `BITCOUNT` returns on a string holding the same bits. If the core type
   lands, the module's commands map one-to-one onto it.
3. **64-bit offsets** for IDs past 2^32, which the core PR lacks.
4. **Clear migration path.** `RB.EXPORT ... FORMAT PORTABLE` produces exactly
   what core `BITIMPORT` reads. `RB.CONVERT key STRING` gives a plain string
   that every Valkey version understands.
5. **Feeds back upstream.** The 64-bit design and the test suites (differential
   tests against strings, fuzzing) can inform the core work on 64-bit offsets.

Non-goals: compatibility with redis-roaring's `R.*` API (fjmaco/valkey-roaring
covers that), and replacing the core type if it lands.

## 5. Use cases

| Use case | Typical shape | What it needs |
|---|---|---|
| Sparse membership by user/device ID | 32-bit IDs, low density | low memory, fast `GETBIT`/`SETBIT` |
| Audience segmentation, cohort intersection | many bitmaps, `AND`/`OR` | fast `BITOP`, cardinality |
| Snowflake IDs, int64 timestamps | 64-bit, clustered high bits | 64-bit offsets, cheap scattered inserts |
| Sending membership sets between services | large sets | portable export/import, no integer arrays |
| Feature flags, A/B cohorts | dense ranges | run containers, range operations |
| Inverted-index posting lists | sorted IDs | fast union/intersection, iteration (later phase) |

## 6. Requirements

### 6.1 Functional

| ID | Requirement | Phase |
|---|---|---|
| FR-1 | A module data type that holds a compressed bitmap over offsets 0 to 2^63 − 1 | 1 |
| FR-2 | `RB.SETBIT`, `RB.GETBIT`, `RB.BITCOUNT`, `RB.BITPOS`, `RB.BITOP` with the same grammar, replies and errors as the core commands on a string holding the same bits | 1–2 |
| FR-3 | Keep the length in bytes of the equivalent string (`len`), so range arguments and `BITOP` result lengths match strings | 1 |
| FR-4 | `RB.IMPORT` / `RB.EXPORT` in the portable format (32-bit spec and its 64-bit extension) | 2 |
| FR-5 | `RB.CONVERT key BITMAP\|STRING` keeps bits, length and TTL | 2 |
| FR-6 | `RB.BITOP` accepts sources that are roaring keys, string keys or missing keys | 2 |
| FR-7 | Persistence through RDB, `DUMP`/`RESTORE`/`MIGRATE`, AOF rewrite and atomic slot migration | 1–2 |
| FR-8 | `RB.INFO key` for introspection: length, cardinality, min, max, container mix, serialized sizes | 1 |
| FR-9 | `RB.BITFIELD` / `RB.BITFIELD_RO` | 4 |
| FR-10 | Extensions beyond core: multi-offset writes, range fill, rank/select, cursor iteration, operations that return only a cardinality | 4 |

### 6.2 Non-functional

| ID | Requirement |
|---|---|
| NFR-1 | **Correctness:** differential tests show identical replies to string bitmaps for offsets below 2^32 |
| NFR-2 | **Safety:** every external payload (RDB, `RESTORE`, `RB.IMPORT`, AOF, full sync, slot migration) is size-checked, deserialized with bounds checks, and structurally validated. No crash on malformed input (fuzzed) |
| NFR-3 | **Bounded work:** no command creates unbounded containers or CPU work from a small input. Range-producing operations are capped by configuration |
| NFR-4 | **Memory accounting:** every allocation goes through the Valkey allocator, so `INFO memory` and `maxmemory` are exact. `MEMORY USAGE` tracks the memory `DEL` frees, within a stated tolerance |
| NFR-5 | **Replication safety:** results depend only on commands and key types, never on node config. Commands replicate verbatim |
| NFR-6 | **Compatibility:** loads on Valkey 9.0 and later, so atomic slot migration is always available. Opts into it, and into forkless operations (9.2+), so it never blocks those server features |
| NFR-7 | **Performance:** point operations within about 2× of the core PR's measured times, and set operations far faster than string bitmaps on sparse data. Benchmarks published using the core PR's datasets |
| NFR-8 | **Portability:** Linux x86_64 and aarch64 (and macOS for development). No dependency outside crates.io besides a C compiler, if the CRoaring engine is chosen |

## 7. Constraints of being a module

| Constraint | Impact | Response |
|---|---|---|
| A module cannot override built-in commands or make them accept a new type | `SETBIT`/`BITCOUNT`/... on a module key reply `WRONGTYPE` | A prefixed command family (`RB.*`) with core semantics |
| `TYPE` reports the module type name, not `bitmap` | Clients cannot tell it apart from core bitmaps by `TYPE` | A distinct name, `rb-bitmap`. `SCAN ... TYPE rb-bitmap` works |
| Module type names are exactly 9 characters and global per server, and RDB identifies values by type name and encoding version | A name collision lets another module parse our RDB payloads | Avoid names that are taken: `reroaring` and `roaring64` (redis-roaring), `vrroaring` and `vroarng64` (fjmaco). Use `rb-bitmap` |
| `CLUSTER MIGRATESLOTS` fails server-wide if any module lacks `HANDLE_ATOMIC_SLOT_MIGRATION` (9.0+) | Not opting in would break slot migration for the whole server | Opt in. Atomic slot migration uses the AOF rewrite callback |
| Forkless operations are blocked unless every module sets `HANDLE_FORKLESS` (9.2+) | RDB save callbacks may run on a background thread. Opening a key for write can return NULL | Keep save callbacks read-only and global counters atomic. Handle NULL keys |
| RESP integers are signed 64-bit | Offsets ≥ 2^63 cannot be returned by `BITPOS` | Limit offsets to [0, 2^63 − 1] |
| Client arguments are limited by `proto-max-bulk-len` | Very large `RB.IMPORT`/`RESTORE` payloads cannot come from clients | Same as core. RDB, AOF, replication and slot migration are not affected |
| Commands run on the main thread | Large `BITOP`s block the server | Cap range operations. Consider background execution later |

## 8. Engine options

| | [croaring](https://crates.io/crates/croaring) 2.9 (CRoaring bindings) | [roaring](https://crates.io/crates/roaring) 0.12 (roaring-rs) |
|---|---|---|
| Same engine as core PR / Redis 8.12 | yes | no |
| 64-bit structure | `Bitmap64`: CRoaring `roaring64`, a radix tree that avoids top-level array shifts on scattered inserts | `RoaringTreemap`: a `BTreeMap` of 32-bit bitmaps |
| SIMD | runtime dispatch (AVX2/AVX-512, NEON) | `simd` feature, nightly only |
| Allocator routing | `configure_rust_alloc()` routes CRoaring through Rust's global allocator, which is `ValkeyAlloc` in the module | Native Rust, so it goes through `ValkeyAlloc` with no extra step |
| Validated deserialization | CRoaring `*_portable_deserialize_safe` + `*_internal_validate`. **Verify croaring-rs exposes the 64-bit versions (DESIGN M0, S1)** | `deserialize_from` validates. `deserialize_unchecked_from` skips validation |
| Container-level defrag | possible in principle through the C structs, but not exposed by the safe API | not possible without forking the crate |
| Build | needs a C compiler. Statically linked, symbols must stay local to the `.so` | `cargo build` only |
| Memory safety | FFI behind a maintained safe wrapper | pure safe Rust |
| Differentiation from fjmaco | yes | no (same stack) |

**Approach: implement both and let measurements decide.** Neither engine wins
on paper. The C engine has SIMD and a radix tree suited to scattered 64-bit
values. The Rust engine is pure safe Rust with a simpler build. Both sit behind
one `RoaringEngine` trait (static dispatch, one engine per build) and are
carried through core parity (M2). A bake-off then picks the default by the
**best overall performance and memory usage**, after both pass the
correctness, safety and allocator gates (DESIGN §16). The RDB format is
engine-independent (DESIGN §7), so the choice can be revisited later without
touching stored data. Cost: the engine wrapper is written twice (a few hundred
lines) and CI runs twice as long until the decision.

## 9. SDK capability check (valkeymodule-rs 0.2.0)

Checked against the local checkout (`valkey-module` 0.2.0) and valkey-bloom, its
main production user:

| Need | Available | Notes |
|---|---|---|
| Data type with `rdb_load/save`, `aof_rewrite`, `mem_usage`, `digest`, `free`, `free_effort`, `copy`, `defrag` | yes | `ValkeyType::new` with raw `RedisModuleTypeMethods`, as in valkey-bloom |
| RDB helpers | yes | `raw::save_unsigned`, `save_slice`, `load_unsigned`, `load_string_buffer` |
| Module configs (i64, string, bool, enum) | yes | `configurations:` in `valkey_module!` |
| INFO section | yes | `#[info_command_handler]` |
| ACL categories | yes | `acl_categories:` plus per-command categories |
| Module options, including `HANDLE_ATOMIC_SLOT_MIGRATION` and `HANDLE_FORKLESS` | yes | `ctx.set_module_options(ModuleOptions::...)` |
| Defrag API | yes | `src/defrag.rs` |
| Valkey allocator as global allocator | yes | `allocator: (ValkeyAlloc, ValkeyAlloc)` |
| Version gates | yes | features `min-valkey-compatibility-version-9-0`, `-9-2` |
| Key specs / `COMMAND DOCS` | partial | first/last/step positions in the macro. Command JSON docs as valkey-bloom does (to confirm) |

## 10. Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Core PR merges and makes the 32-bit use case redundant | medium | medium | Positioning: 64-bit, older releases, one-to-one migration. Coordinate on #1480 |
| Core adds 64-bit offsets as well | low–medium | high | Same: aligned semantics make the module a smooth on-ramp. Contribute findings upstream |
| An engine lacks safe 64-bit deserialize or validate | medium (croaring-rs) | high | Checked in M0 (S1): both have one, but they accept different payloads. The codec's own envelope walk defines what is accepted (DESIGN §8). Gate G2 |
| C engine gets misaligned memory on libc-malloc servers (including ASAN builds) | certain on libc builds (M0) | high | Aligned allocator over `ValkeyAlloc` via `configure_custom_alloc` (DESIGN §10). Alignment is part of gate G3 |
| Bake-off result is close or architecture-dependent | medium | low | Weights fixed before measuring. Rust engine wins ties within 5%. Engine can be switched later (portable RDB format) |
| Maintaining two engines slows M1–M2 | medium | low | Thin trait, shared tests. Second engine demoted to CI-only after the decision |
| Range operations (`NOT`, `CONVERT`, fill) on huge `len` explode memory | high without guard | high | `rbitmap.max-op-range-bits` cap (default 2^32 bits) |
| Malformed payloads crash the server | medium | critical | Validated deserialization on every path, plus fuzzing with ASAN |
| `MEMORY USAGE` inaccurate | medium | low | Estimate from container stats. Test against `DEL` deltas |
| Defrag less effective than core (no container-level moves) | high | low–medium | Rebuild with size bounds. Container-level defrag later if the engine allows |
| Overlap with fjmaco/valkey-roaring confuses users | medium | low | Different prefix, type name and positioning. Cross-link in README |

## 11. Sources

- valkey-io/valkey#1480 (discussion and survey) and PR #5344, including
  `design-docs/roaring-bitmaps.md` on `lemire/valkey@roaring-bitmap-type`
- redis/redis#15296 and #15331 (Redis 8.12 compressed bitmaps), as summarized in the core design doc
- aviggiano/redis-roaring README and `src/r_32.c` and `src/r_64.c` (type names)
- fjmaco/valkey-roaring README and `src/lib.rs` (type names)
- Roaring format spec: https://roaringbitmap.github.io/RoaringFormatSpec/
- docs.rs: `croaring` 2.9.0, `roaring` 0.12.0
- Local checkouts: `valkeymodule-rs` 0.2.0 (commit 15ddf46), `valkey-bloom` (commit 74d7eb1), `valkey` tags 8.1.12 to 9.2.1 (`valkeymodule.h` module options)
