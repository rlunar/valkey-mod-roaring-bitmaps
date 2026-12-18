# Design: valkey-mod-roaring-bitmaps

Status: draft for review · Last updated: 2026-12-18 (M0 findings) · Background: [ANALYSIS.md](ANALYSIS.md) · M0: [M0-RESULTS.md](M0-RESULTS.md)

## 1. Goals and non-goals

**Goals**

- Compressed bitmaps on Valkey 9.0 and later, written in Rust on
  [valkeymodule-rs](https://github.com/valkey-io/valkeymodule-rs).
- **Core-aligned semantics:** for every command, `RB.<CMD>` on a roaring key
  replies exactly like `<CMD>` on a string key holding the same bits (per
  [valkey-io/valkey#5344](https://github.com/valkey-io/valkey/pull/5344)).
- **64-bit offsets** (0 to 2^63 − 1).
- Portable-format import/export for exchange with application Roaring libraries
  and for migration to the core type.
- Production-grade: persistence, replication, cluster and atomic slot
  migration, defrag, lazy free, memory accounting, validated deserialization.

**Non-goals**

- redis-roaring `R.*` compatibility (covered by fjmaco/valkey-roaring).
- Making core commands (`SETBIT`, `TYPE`, ...) understand the module type. A
  module can't do that.
- A global switch that silently converts strings (rejected by the core design
  because of replication hazards).

## 2. Decisions

| # | Decision | Rationale |
|---|---|---|
| D1 | Command prefix `RB.` | A dotted prefix marks module commands. Doesn't collide with `R.*` modules or core names |
| D2 | Module name `rbitmap`, type name `rb-bitmap` | Type names must be 9 characters and unique. Avoids `reroaring`, `roaring64`, `vrroaring`, `vroarng64` |
| D3 | One type, 64-bit domain | A bitmap whose values all fit in 32 bits has negligible 64-bit overhead. One command family and one RDB format |
| D4 | Offsets limited to [0, 2^63 − 1] | Every reply stays a RESP integer. Revisit if there's demand for the full u64 range |
| D5 | Keep `len`, the byte length of the equivalent string | Required for `BITCOUNT`/`BITPOS` ranges, `BITPOS 0`, and `BITOP` lengths to match strings |
| D6 | Implement **two engines** behind one internal trait: C (`croaring::Bitmap64`, CRoaring) and Rust (`roaring::RoaringTreemap`, roaring-rs). Carry both through M2, then pick the default in a measured bake-off (§16) | The trade-offs are real (SIMD and radix tree vs pure Rust and a simple build). Benchmarks decide, not guesses |
| D7 | RDB stores the 64-bit **portable** serialization, not a native or frozen format | Stable across library versions and engines, and the same bytes `RB.EXPORT` produces |
| D8 | All commands replicate verbatim | Results depend only on arguments and key types (core §5) |
| D9 | Range-producing operations are capped by `rbitmap.max-op-range-bits` | 64-bit `len` makes `NOT` or `CONVERT` unbounded otherwise |
| D10 | Opt into `HANDLE_IO_ERRORS`, `HANDLE_REPL_ASYNC_LOAD`, `HANDLE_ATOMIC_SLOT_MIGRATION`, `HANDLE_FORKLESS` (9.2+) | Never block server features, and support diskless load |
| D11 | Minimum server: Valkey 9.0 | Atomic slot migration is always available, so `HANDLE_ATOMIC_SLOT_MIGRATION` is unconditional, and there is no pre-9.0 code path or CI leg. Users on 8.x keep string bitmaps until they upgrade |

## 3. Architecture

Diagrams (system context, components, payload pipeline) in ASCII, Mermaid and
D3: [ARCHITECTURE.md](ARCHITECTURE.md).

```
Client ─► Valkey server ─► rbitmap module (cdylib)
                              ├── commands/*  parse ─► validate ─► mutate ─► reply ─► replicate ─► notify
                              ├── value.rs    RbValue { bits: Engine, len: u64 }  (invariants)
                              ├── engine/     RoaringEngine trait + C and Rust implementations (the only engine-aware code)
                              ├── datatype.rs ValkeyType "rb-bitmap" + callbacks
                              ├── codec.rs    portable (32/64) serialize, bounded+validated deserialize
                              ├── config.rs   module configs
                              └── metrics.rs  INFO section, atomic counters
```

Planned repository layout:

```
Cargo.toml  build.sh  deny.toml
src/
  lib.rs                 valkey_module! registration, init (options, allocator hook), deinit
  engine/mod.rs          RoaringEngine trait: insert/remove/contains/cardinality/range_cardinality,
                         min/max/rank/select, and/or/xor/flip_range, iter, stats,
                         portable (de)serialize. `Engine` type alias picked by cargo feature
  engine/croaring.rs     C engine: croaring::Bitmap64          (feature `engine-croaring`)
  engine/roaring_rs.rs   Rust engine: roaring::RoaringTreemap  (feature `engine-roaring`)
  value.rs               RbValue + invariant checks
  codec.rs               PORTABLE / PORTABLE64 encode, decode_validated
  datatype.rs            RB_TYPE + extern "C" callbacks
  args.rs                offset/bit/range/BYTE|BIT parsing, core-identical error strings
  commands/{bit,bitop,io,info}.rs
  commands/json/*.json   COMMAND DOCS metadata
  config.rs  metrics.rs
tests/                   Python integration tests (valkey-test-framework)
fuzz/                    cargo-fuzz targets (codec, args)
benches/                 criterion micro-benchmarks per engine + end-to-end bake-off scripts (§16)
docs/
```

## 4. Data model

```rust
pub struct RbValue {
    bits: Engine, // impl RoaringEngine, picked at compile time (D6)
    len: u64,     // length in bytes of the equivalent string (D5)
}
```

**Bit order.** Offset `i` is value `i` in the bitmap. When converting to or
from a string, offset `i` maps to byte `i / 8`, bit `7 - (i % 8)` (most
significant bit first), exactly as Valkey's `SETBIT` does.

**Invariants**, checked in debug builds and on every load:

1. `bits` is empty, or `max(bits) < len * 8`.
2. `len ≤ MAX_LEN = 2^60` (the byte length for offset 2^63 − 1).
3. `max(bits) ≤ 2^63 − 1`.

**Length changes:** `RB.SETBIT` sets `len = max(len, offset / 8 + 1)`, even when
the bit is cleared, as strings do. `RB.BITOP` sets the result `len` to the
longest source. `RB.IMPORT` sets `len` to the minimal length, or to `LEN` if
given. `RB.CONVERT BITMAP` takes the string's length. Nothing else changes
`len`.

**Limits:**

| Limit | Default | Applies to |
|---|---|---|
| offset | ≤ 2^63 − 1 | all offset arguments |
| `rbitmap.max-op-range-bits` | 2^32 | operations that touch a whole range: `RB.BITOP NOT` (`8·len`), `RB.CONVERT` in both directions, and range fills (phase 4). It bounds created containers to `range / 2^16` |
| `proto-max-bulk-len` | server | `RB.CONVERT key STRING` result. Client-supplied payloads (enforced by the server) |
| `maxmemory` | server | every growing command is `deny-oom` |

Point writes (`RB.SETBIT`) add at most one container each, so they aren't
range-capped. `maxmemory` bounds total growth.

## 5. Commands

Flags and ACL categories are copied from the core command's JSON in
`valkey/src/commands/` for each version, plus the module category `@roaring`.
Key specs give each command's key positions for cluster routing.

### 5.1 Phase 1–2: core parity

| Command | Core equivalent | Keys | Reply |
|---|---|---|---|
| `RB.SETBIT key offset 0\|1` | `SETBIT` | 1 | previous bit |
| `RB.GETBIT key offset` | `GETBIT` | 1 | bit |
| `RB.BITCOUNT key [start end [BYTE\|BIT]]` | `BITCOUNT` | 1 | integer |
| `RB.BITPOS key 0\|1 [start [end [BYTE\|BIT]]]` | `BITPOS` | 1 | integer (−1 if none) |
| `RB.BITOP AND\|OR\|XOR\|NOT dest src [src ...]` | `BITOP` | 2..−1 | length of result in bytes |
| `RB.IMPORT key payload [FORMAT PORTABLE\|PORTABLE64] [LEN bytes]` | `BITIMPORT` | 1 | `OK` |
| `RB.EXPORT key [FORMAT PORTABLE\|PORTABLE64]` | `BITEXPORT` | 1 | bulk string, or null if missing |
| `RB.CONVERT key BITMAP\|STRING` | `BITCONVERT` | 1 | 1 if changed, 0 if not |
| `RB.INFO key [field]` | none (module) | 1 | map / value |

Semantics to match core exactly (tested differentially, §15):

- **Missing keys** behave as empty strings of length 0: `RB.GETBIT` → 0,
  `RB.BITCOUNT` → 0, `RB.BITPOS key 1` → −1, `RB.BITPOS key 0` → 0.
- **Ranges:** `start`/`end` are inclusive, negative values count from `len`,
  and the units are `BYTE` (default) or `BIT`, as in the core grammar of the
  running server version.
- **`RB.BITPOS key 0`** with no `end`, on a bitmap whose bits are all set up to
  `len`, returns `len * 8` (the first clear bit past the string). With an
  explicit `end`, it returns −1.
- **`RB.BITOP`:** reads every source before writing `dest` (which may be a
  source). `maxlen` is the longest source's length, with missing keys counting
  as 0. If `maxlen` = 0, `dest` is deleted and the reply is 0. Otherwise `dest`
  becomes a roaring bitmap of `maxlen` bytes. Sources may be roaring keys,
  **string keys** (read through the string DMA API) or missing keys. Any other
  type replies `WRONGTYPE`. `NOT` takes exactly one source and complements
  within `[0, 8·maxlen)`, subject to D9.
- **`RB.IMPORT`** replaces any value and TTL, like `SET`. `FORMAT PORTABLE`
  (the default, the same as core `BITIMPORT`) is the 32-bit spec.
  `PORTABLE64` is the spec's 64-bit extension. The payload goes through §8.
  `LEN` must be at least the minimal length and at most `MAX_LEN`.
- **`RB.EXPORT`** works on roaring keys and on **string keys** (as core
  `BITEXPORT` does). `FORMAT PORTABLE` fails with an error if any offset is
  ≥ 2^32.
- **`RB.CONVERT key BITMAP`** turns a string into a roaring key, keeping its
  bits, `len` and TTL. On a missing key, it creates an empty bitmap (`len` 0).
  On a roaring key it does nothing and replies 0. **`RB.CONVERT key STRING`**
  does the reverse, refusing results longer than `proto-max-bulk-len` or
  `max-op-range-bits / 8`.
- **Errors** match core text wherever there's a core equivalent: `ERR bit
  offset is not an integer or out of range`, `ERR bit is not an integer or out
  of range`, `ERR syntax error`, `ERR invalid Roaring bitmap payload`, and
  `WRONGTYPE ...`. Module-only errors start with `ERR rbitmap:`.

`RB.INFO` fields: `len`, `cardinality`, `min`, `max`, `containers` (with the
array/bitset/run split where the engine exposes it), `portable_size`,
`portable64_size`, `memory_estimate`.

### 5.2 Phase 4: extensions (candidates, not committed)

`RB.BITFIELD` / `RB.BITFIELD_RO` (core parity). Beyond core: `RB.MSETBIT key
0|1 offset [offset ...]`, `RB.FILLRANGE key start end 0|1`, `RB.RANK key
offset`, `RB.SELECT key n`, `RB.SCAN key cursor [COUNT n]` (iterate set
offsets), `RB.BITOPCARD op key [key ...]` (cardinality without storing), and
`RB.JACCARD key1 key2`. Each one needs its own short design note before
implementation.

## 6. Type identity and interaction with core commands

- `TYPE key` → `rb-bitmap`. `SCAN 0 TYPE rb-bitmap` works.
- Core string and bit commands on a roaring key reply `WRONGTYPE`. `RB.*`
  writes on a key of another non-string type reply `WRONGTYPE`.
- `RB.SETBIT` and `RB.IMPORT` create roaring keys. They never convert an
  existing string in place: only `RB.CONVERT` does that (core §7 rule). An
  `RB.SETBIT` on a string key replies `WRONGTYPE`, which tells the user to run
  `RB.CONVERT`. (Open question Q5: accept string keys and write as string?)
- `COPY`, `RENAME`, `MOVE`, `DEL`/`UNLINK`, `EXPIRE` work through the type
  callbacks.

## 7. Persistence

**RDB (encoding version 1):**

```
save_unsigned(len)        u64
save_unsigned(flags)      u64, reserved = 0
save_slice(payload)       PORTABLE64 serialization (D7)
```

- On load, refuse `encver > 1` with a logged error.
- Validate per §8, and check invariants 1–3. Any failure is a load error.
  `HANDLE_IO_ERRORS` lets the server handle it cleanly.
- Version bumps add fields at the end. Older encvers stay loadable forever.

**AOF rewrite and atomic slot migration** emit one command per key:
`RB.IMPORT key <PORTABLE64 payload> FORMAT PORTABLE64 LEN <len>`. A single
command keeps the key atomic, and `LEN` avoids core's trailing `SETBIT ... 0`.
Atomic slot migration uses this callback, which is why D10 opts in.

**`DUMP` / `RESTORE` / `MIGRATE`** use the RDB callbacks. As in core, a payload
larger than `proto-max-bulk-len` cannot be sent back as a client argument.
That's documented, and doesn't affect RDB, AOF, replication or slot migration.

**Digest (`DEBUG DIGEST`)** is computed over the set offsets in ascending order
plus `len`, so it doesn't depend on which containers are used.

## 8. Validating untrusted payloads

Applies to `RB.IMPORT`, RDB load, `RESTORE`, full sync, AOF replay and slot
migration, always, regardless of `sanitize-dump-payload`. M0 showed that the
engines' own deserializers accept different payloads, and neither is enough
alone ([M0-RESULTS](M0-RESULTS.md#g2-payload-validation)). croaring accepts
trailing bytes. roaring-rs accepts 64-bit buckets out of order or repeated,
and on a duplicate it silently keeps only the last bucket. So
`codec::decode_validated` checks the bytes itself before any engine sees them:

1. **Envelope walk** (engine-independent). One strict pass over the bytes
   that allocates nothing in proportion to declared sizes. It rejects:
   - truncation, trailing bytes, impossible counts and bad cookies;
   - 64-bit buckets, container keys or array values not in strictly
     increasing order;
   - a bitset whose popcount differs from its descriptor;
   - run containers with zero, overlapping, adjacent or out-of-chunk runs.

   It returns the cardinality, the max and the largest run count.
2. **Bounded deserialization**, as a second line of defense: CRoaring
   `*_portable_deserialize_safe` + `*_internal_validate` (C engine), or
   roaring-rs `deserialize_from` (Rust engine). Never `*_unchecked`.
3. **Domain:** `max < 2^63`, and `max < len·8` when `len` is supplied.
4. **Normalize:** drop empty 64-bit buckets, and convert any run container
   with more than 2,047 runs (core §2.4 rule) so a container's memory stays
   bounded.

The acceptance set is CRoaring's, which is also what core `BITIMPORT`
accepts (`deserializeRoaring` in #5344). Two non-canonical shapes are
therefore accepted:

- a run container whose descriptor cardinality disagrees with its runs (the
  runs are authoritative);
- an empty 64-bit bucket, which is dropped.

The 32-bit header's offsets aren't checked, because both engines and core
ignore them. Output is always canonical. A 3M-payload mutation differential
found no payload that the two engines' validated pipelines disagree on.

Failures: `RB.IMPORT` → `ERR invalid Roaring bitmap payload` and the key is
unchanged. RDB, `RESTORE` and full sync → treated as corrupt data, the same as
other types.

## 9. Replication, cluster, notifications, ACL

- **Replication:** every write calls `ctx.replicate_verbatim()` (D8). There is
  no node-dependent behavior, and no configuration influences a result's type
  or contents. The `max-op-range-bits` check runs only on the primary, because
  commands from the primary and AOF loading are always accepted (same rule as
  core's `mustObeyClient`).
- **Cluster:** `RB.BITOP` requires all keys in the same slot (key specs
  2..−1). Use hash tags. Other commands take one key.
- **Keyspace events:** use core's event names: `setbit` (`RB.SETBIT`), `set`
  (`RB.BITOP` dest, `RB.IMPORT`), `del` (`RB.BITOP` with `maxlen` 0),
  `bitconvert` (`RB.CONVERT`, after `new` when it creates the key). Class:
  string (`$`), as core recommends (open question Q3).
- **ACL:** each command joins its core command's categories (for example
  `@bitmap`, `@write`) plus `@roaring`.
- **WATCH:** keys are signaled modified implicitly when closed after a write.
  Commands that don't change anything don't signal.

## 10. Memory

- **Allocator:** `allocator: (ValkeyAlloc, ValkeyAlloc)`. The Rust engine
  allocates through it with no extra step. The C engine installs an aligned
  allocator at module load with `croaring::configure_custom_alloc`. That
  allocator over-allocates from `ValkeyAlloc` and aligns by hand, because
  CRoaring needs 32- or 64-byte-aligned bitset words and `ValkeyAlloc` only
  provides that alignment on jemalloc servers (M0, G3). Either way, every
  allocation is a Valkey allocation, `INFO memory` and `maxmemory` are exact,
  and alignment holds on both jemalloc and libc servers (bake-off gate G3).
- **`MEMORY USAGE`:** the `mem_usage` callback estimates struct size plus,
  per container, the type's payload bytes plus fixed overhead, using engine
  statistics. The estimate is calibrated in tests against `used_memory` before
  and after `DEL` (target: within ±10%).
- **Lazy free:** `free_effort` = number of containers, so large bitmaps are
  freed on a background thread. CRoaring frees through `ValkeyAlloc`
  (`ValkeyModule_Free` is thread-safe).
- **Defrag (`rbitmap.defrag-enabled`, default on):**
  - v1 moves the `RbValue` struct with `ValkeyModule_DefragAlloc`. It rebuilds
    bitmaps under `rbitmap.defrag-max-rebuild-bytes` (copy, swap, free).
    Larger ones are counted as skipped.
  - Later: container-level, incremental defrag with a cursor (like core's 64
    containers per step), if the engine exposes container pointers safely.
  - Effectiveness is measured in M3 with the `memefficiency` test pattern.

## 11. Configuration

| Name | Type | Default | Range | Notes |
|---|---|---|---|---|
| `rbitmap.max-op-range-bits` | i64 | 4294967296 (2^32) | 2^16 to 2^48 | D9. Primary-side check only |
| `rbitmap.defrag-enabled` | bool | yes | | §10 |
| `rbitmap.defrag-max-rebuild-bytes` | i64 | 8388608 (8 MiB) | 0 to 1 GiB | §10. 0 means only move the struct |

There's deliberately no configuration that changes command results (D8).

## 12. Observability

`INFO rbitmap`:

| Field | Meaning |
|---|---|
| `rbitmap_num_objects` | live roaring keys |
| `rbitmap_imports`, `rbitmap_exports` | payload counts |
| `rbitmap_invalid_payloads` | rejected payloads (§8) |
| `rbitmap_range_cap_rejections` | D9 rejections |
| `rbitmap_defrag_hits`, `rbitmap_defrag_misses`, `rbitmap_defrag_skipped` | defrag |

All counters are `AtomicU64`, because RDB save may run on a background thread
(forkless, 9.2+).

## 13. Server compatibility

| Valkey | Supported | Notes |
|---|---|---|
| 9.0.x, 9.1.x | yes | `HANDLE_IO_ERRORS`, `HANDLE_REPL_ASYNC_LOAD`, `HANDLE_ATOMIC_SLOT_MIGRATION` |
| 9.2.x, unstable | yes | plus `HANDLE_FORKLESS`: tolerate NULL from opening a key for write (reply `-BUSY`-style error), and keep the RDB save callback read-only |
| 8.1.x and earlier | no | D11 |

`OnLoad` checks the server version and refuses to load below 9.0, with a
clear log line. Options are set from the server version detected at load,
using the SDK's version features where possible. Redis compatibility is not a goal.

## 14. Migration paths

| From → to | How |
|---|---|
| String bitmap → module | `RB.CONVERT key BITMAP` |
| Module → string bitmap | `RB.CONVERT key STRING` (if the result fits) |
| Module → core type (if #5344 lands) | `RB.EXPORT key FORMAT PORTABLE` → `BITIMPORT key payload`. 32-bit offsets only. Helper script in M4 |
| Application ↔ module | Any Roaring library: portable (32-bit) or 64-bit portable bytes |
| redis-roaring / fjmaco → module | Their export (fjmaco `R.EXPORT`) or integer arrays → `RB.IMPORT` (helper script, M4) |

## 15. Testing

| Layer | What |
|---|---|
| Unit (`cargo test --features enable-system-alloc`) | `args` parsing, `value` invariants, `codec` round trips, range arithmetic (negative indexes, BYTE/BIT) |
| Property (proptest) | random operation sequences against a reference model (`BTreeSet<u64>` + `len`), run on **both engines**. Cross-check: each engine decodes the other's portable output to the same set |
| **Differential (integration)** | random sequences sent to a string key and to an `RB.` key on a real server, with identical replies required (offsets < 2^32). This is the core-parity contract |
| Integration (Python, valkey-test-framework, as in valkey-bloom) | persistence (`SAVE`/`DEBUG RELOAD`/restart), AOF rewrite, `DUMP`/`RESTORE`, replication (incl. diskless async load), cluster + `CLUSTER MIGRATESLOTS`, keyspace events, ACL categories, `MULTI`, Lua, `COPY`/`RENAME`, `MEMORY USAGE` vs `DEL` delta, defrag, lazy free, limits |
| Interop fixtures | PORTABLE64 payloads from croaring, roaring-rs, pyroaring and Java (`Roaring64NavigableMap`, `Roaring64Bitmap`) in `tests/fixtures/portable64/` (M0). Go and 32-bit PORTABLE fixtures still to add |
| Fuzzing | `cargo-fuzz` on `codec::decode_validated` and `args`, with M0's crafted matrix and mutation differential as seeds. Mutated `RB.IMPORT`/`RESTORE` against an ASAN/UBSAN Valkey build in CI nightly. Those builds use libc malloc, which is why the C engine's aligned allocator (§10) is required |
| Benchmarks | engine bake-off (§16). For context only: strings, the core PR branch, fjmaco/valkey-roaring and Redis 8.12 on the core PR §9 datasets, with server-side `commandstats` |

CI (GitHub Actions): fmt, clippy `-D warnings`, `cargo deny`, and unit and
property tests on every push. Integration tests run on a matrix of Valkey 9.0,
9.1, 9.2 and unstable × x86_64 and aarch64 × **both engines** until the
bake-off decision. After it, the full matrix runs on the chosen engine, and
the other engine runs only the unit and property suites. Fuzzing runs nightly
on the chosen engine. A symbol check (`nm -D --defined-only`) asserts that
only the module entry points are exported, with no `roaring_*` symbols.

## 16. Engine bake-off

Both engines implement the same `RoaringEngine` trait and are carried through
M2 (core parity), so they're compared end to end on identical commands. The
default engine is the one with the **best overall performance and memory
usage**, measured as below.

| | C engine | Rust engine |
|---|---|---|
| Crate | `croaring` (CRoaring bindings) | `roaring` (roaring-rs) |
| 64-bit type | `Bitmap64` (radix tree) | `RoaringTreemap` (`BTreeMap` of 32-bit bitmaps) |
| Cargo feature | `engine-croaring` | `engine-roaring` |

The trait uses static dispatch (one engine per build), so the abstraction adds
no cost to what is measured.

### 16.1 Gates (pass/fail, checked before scoring)

| Gate | Requirement |
|---|---|
| G1 | Unit, property and differential suites pass |
| G2 | Every external payload goes through the envelope walk, then bounded deserialization and validation (§8). No unchecked path. The mutation differential finds no payload the engines disagree on |
| G3 | Every allocation goes through `ValkeyAlloc`: `used_memory` returns to its baseline after `DEL` / `FLUSHALL`. Allocations honor the requested alignment on jemalloc and libc servers |
| G4 | Only the module entry points are exported (symbol check) |
| G5 | Builds on stable Rust for linux x86_64 and aarch64 |

An engine that fails a gate is out of the running until fixed and re-measured.

### 16.2 Datasets

- **Comparable with the core PR (§9 of its design doc):** 0.01%, 1% and 50% of
  100M random IDs; 10 runs of 1M IDs in 100M; 100k random 32-bit IDs.
- **64-bit:** 1M Snowflake-style IDs (ms timestamp << 22 | worker | sequence)
  over 24 h; 1M uniform random values below 2^63; 10M values clustered in a few
  high-32-bit buckets.

### 16.3 Metrics

| Category | Metrics |
|---|---|
| Memory | `used_memory` delta per key (primary metric). RDB size. `MEMORY USAGE` error against the delta (reported, not scored) |
| Point ops | `RB.SETBIT` (including writes that create or empty containers), `RB.GETBIT`: server-side µs/call (`INFO commandstats`), plus client-side p50/p99 under pipelined load |
| Aggregates and set ops | `RB.BITCOUNT` (full and ranged), `RB.BITPOS`, `RB.BITOP AND/OR/XOR/NOT` |
| Persistence and transfer | RDB save and load time, AOF rewrite time, `RB.IMPORT` / `RB.EXPORT` throughput |

Runs use the same Valkey build with pinned CPUs, best of 5 (the median is also
recorded), on x86_64 (AVX2/AVX-512 present) and aarch64 (NEON).

### 16.4 Scoring and decision rule

1. For each metric and dataset, take the ratio to the better engine (1.0 = best).
2. Combine ratios within a category with a geometric mean, then across
   categories with these weights (fixed **before** measuring):

   | Category | Weight |
   |---|---|
   | Memory | 35% |
   | Point ops | 25% |
   | Aggregates and set ops | 25% |
   | Persistence and transfer | 15% |

3. Score each architecture separately. The overall score is the mean of x86_64
   and aarch64.
4. **The highest overall score wins.** If the scores are within 5% (noise),
   prefer the Rust engine (no C toolchain, pure safe Rust, simpler supply
   chain).
5. Any case where the winner is more than 2× worse than the loser on a core
   dataset is called out in the decision record, even if the engine wins
   overall.

### 16.5 Outputs and what follows

- `docs/ENGINE-DECISION.md`: the decision record, with raw numbers,
  environment, commit SHAs and the score breakdown.
- `benches/bakeoff/`: scripts that reproduce the whole run with one command.
- The winner becomes the default feature. The other engine stays as a
  non-default feature for CI cross-checks until v1.0, then is kept or removed.
- The RDB and AOF formats are engine-independent (D7), so the engine can be
  switched later, for example if a new library release changes the result,
  without touching stored data.

## 17. Build and release

- `cargo build --release` produces `target/release/librbitmap.so`. Load it with
  `--loadmodule` or `MODULE LOAD`. Building needs libclang, because
  valkey-module generates its bindings with bindgen. `build.rs` links the
  cdylib with `-z start-stop-visibility=hidden`. Otherwise lld (Rust's default
  linker on x86_64 linux) exports the `__start_linkm*` section symbols of the
  SDK's `linkme` registries (M0, G4).
- Features: `engine-croaring` / `engine-roaring` (mutually exclusive, enforced
  with `compile_error!`; the default is set by the bake-off),
  `min-valkey-compatibility-version-9-0` (default), `enable-system-alloc`
  (tests).
- Releases: tagged GitHub releases with `.so` artifacts for linux-x86_64 and
  linux-aarch64, checksums and SBOM. A container image is optional (M4).

## 18. Milestones

| Milestone | Scope | Exit criteria |
|---|---|---|
| **M0: Design + engine gates** | Review these docs. **S1:** check both engines against gates G2–G5 early: croaring 2.9 `Bitmap64` portable serialize, safe deserialize and validate, `configure_rust_alloc` with `ValkeyAlloc`, symbol visibility; roaring-rs `RoaringTreemap` portable 64-bit round trip and validated deserialize. **S2:** cross-language PORTABLE64 fixtures | Both engines clear the early gates, or the blocker is documented. Fixtures pass. **Status:** done on x86_64 and aarch64. Both engines stay in ([M0-RESULTS](M0-RESULTS.md)) |
| **M1: Skeleton (both engines)** | Cargo project, `valkey_module!`, `RoaringEngine` trait + both implementations, type + RDB/free/copy/mem_usage/digest, `RB.SETBIT`, `RB.GETBIT`, `RB.BITCOUNT` (no range), `RB.INFO`, CI matrix × engine | Both builds load on 9.0–9.2 and survive restart and replication |
| **M2: Core parity + bake-off** | Ranges, `RB.BITPOS`, `RB.BITOP`, `RB.IMPORT`/`RB.EXPORT`/`RB.CONVERT`, AOF rewrite, events, configs, INFO, differential suite, all on both engines. Then run the bake-off (§16) | Differential suite green on both. `docs/ENGINE-DECISION.md` merged and default engine set |
| **M3: Hardening (chosen engine)** | Fuzzing, defrag, lazy free, slot migration, forkless, limits, `COMMAND DOCS`, published comparisons with strings, the core PR, fjmaco and Redis 8.12 | No fuzz crashes for 72h of CPU time. Benchmarks published |
| **M4: Extensions + release** | Phase 4 candidates by demand, migration helpers, keep-or-remove decision for the second engine, v1.0 release | Tagged release with artifacts |

## 19. Open questions

| # | Question | Leaning |
|---|---|---|
| Q1 | Engine: C (croaring) or Rust (roaring-rs)? | Decided by the bake-off (§16). Scoring weights open for review before measuring |
| Q2 | Full u64 offsets (bulk-string replies above 2^63 − 1)? | No for v1 |
| Q3 | Keyspace event class: string `$` (core) or module class? | Follow core's final decision |
| Q4 | Default `max-op-range-bits`: 2^32 (core parity) or higher? | 2^32 |
| Q5 | Should `RB.SETBIT` on a string key write the string (core-like "writes keep type") instead of `WRONGTYPE`? | `WRONGTYPE`. A module writing strings through DMA blurs ownership |
| Q6 | Coordinate with #1480/#5344: share the 64-bit findings and offer the module as a bridge? | Yes, after M0 |
| Q7 | Collaborate with fjmaco/valkey-roaring (shared fixtures, fuzz corpus)? | Ask after M1 |
| Q8 | Eventual inclusion in `valkey-bundle`? | After v1.0, if there's demand |
