# M0 results: engine gates (S1) and PORTABLE64 fixtures (S2)

Status: S1 and S2 done on linux aarch64 and x86_64. All gates pass in CI
(`.github/workflows/m0-spike.yml`, run 50248269613) · 2026-12-18 ·
Design: [DESIGN.md](DESIGN.md) §16.1 and §18

## Summary

| Gate | C engine (croaring) | Rust engine (roaring-rs) |
|---|---|---|
| G2 validated payloads | **pass** with the envelope walker. Alone it accepts trailing bytes | **pass** with the envelope walker. Alone it accepts out-of-order and duplicate buckets |
| G3 allocator routing | **pass** on jemalloc servers. **Fails the alignment contract on libc-malloc servers**, fix below | **pass** |
| G4 exported symbols | **pass** (x86_64 needs a link flag, below) | **pass** (x86_64 needs a link flag, below) |
| G5 stable Rust build | **pass** on aarch64 and x86_64 | **pass** on aarch64 and x86_64 |
| S2 fixtures | reads all 55 files, writes the canonical bytes | reads all 55 files, writes the canonical bytes |

Both engines clear the early gates, so both stay in the bake-off. The work
changed the design in three places, all now in DESIGN.md:

1. **The codec validates payloads itself, not the engine** (§8). The two
   engines accept different payloads, so an engine-independent walker runs
   first and defines what is accepted.
2. **The C engine needs its own aligned allocator** (§10). Bitset containers
   need 32- or 64-byte alignment, and `ValkeyAlloc` only provides that on
   jemalloc servers.
3. **The accepted payloads match core `BITIMPORT`**, including two harmless
   lenient shapes (§8).

## Environment

Neoverse-V1 (aarch64, NEON), Amazon Linux 2023, rustc 1.98.1, croaring 2.9.0
(CRoaring 5.6.1), roaring 0.12.0, valkey-module 0.2.0. Servers: Valkey 9.2.2
(jemalloc 5.3.0), and Valkey 9.0.8 built with `MALLOC=libc` for the alignment
check. Code: [`spikes/s1-engines/`](../spikes/s1-engines/), fixtures:
[`tests/fixtures/portable64/`](../tests/fixtures/portable64/).

## G2: payload validation

Each engine's safe path is `Bitmap64::try_deserialize::<Portable>`
(`roaring64_bitmap_portable_deserialize_safe` followed by
`roaring64_bitmap_internal_validate`) or `RoaringTreemap::deserialize_from`.
Both get an exact-size check.

**Crafted payloads** (28 cases, in `spikes/s1-engines/tests/g2_payloads.rs`). Both engines reject
truncation, bad counts, bad cookies, unsorted or duplicate container keys or
array values, bitset cardinality mismatches, and zero, overlapping, adjacent
or out-of-range runs. They differ on these:

| Payload | croaring | roaring-rs | Core `BITIMPORT` (CRoaring) | Module |
|---|---|---|---|---|
| Trailing bytes after a valid bitmap | **accepts** (reads a prefix) | rejects with our exact-size check | rejects (`deserialize_size == size`) | reject |
| 64-bit buckets out of order | rejects | **accepts** | n/a (32-bit) | reject |
| Duplicate 64-bit bucket | rejects | **accepts, keeps only the last** (silent data loss) | n/a | reject |
| Empty bucket (32-bit bitmap with 0 containers) | accepts | accepts, keeps an empty inner bitmap | n/a | accept and drop |
| Run container whose descriptor cardinality disagrees with its runs | accepts (descriptor ignored) | accepts (descriptor ignored) | accepts | accept (runs are authoritative) |
| Value ≥ 2^63 | accepts | accepts | n/a | reject (domain, D4) |

**Mutation differential:** 3,000,000 random edits (bit flips, interesting
values, truncation, insertion, deletion, splicing) of valid payloads:

| Pipeline | Both accept, same set | Both reject | Only croaring | Only roaring-rs | Both accept, different sets | Panics |
|---|---|---|---|---|---|---|
| Engine only, plus exact size | 199,010 | 2,785,268 | 0 | **15,722** | 0 | 0 |
| Validated (envelope + engine + domain) | 195,509 | 2,804,491 | 0 | **0** | 0 | 0 |

Every payload the validated pipelines accepted re-exported byte-identical
from both engines, and every re-export was canonical: no empty buckets and no
run-descriptor mismatches. The walker never accepted a payload that both
engines refused.

**Conclusion:** neither engine's own path is enough, for different reasons.
The envelope walker (`spikes/s1-engines/src/envelope.rs`, the seed of
`src/codec.rs`) defines the module's acceptance set: CRoaring's, which is also
core's, plus the domain check. It allocates nothing in proportion to declared
sizes and returns the statistics §8 needs: cardinality, max, and the largest
run count (for the 2,047-run rule).

## G3: allocator routing

A test module kept bitmaps in a global store. Three builds of 600k mixed
values each, then a clear, measured by `used_memory`:

| Build | Server malloc | Δ used_memory | Δ after clear | Δ RSS |
|---|---|---|---|---|
| croaring + `configure_rust_alloc` | jemalloc | +63.4 MB | +75 KB | +74 MB |
| croaring, **no hook** (negative control) | jemalloc | **+0.05 MB** | +75 KB | +78 MB |
| roaring-rs | jemalloc | +127.8 MB | +75 KB | +134 MB |
| croaring + hook | libc | +63.7 MB | +75 KB | +84 MB |
| roaring-rs | libc | +142.6 MB | +75 KB | +158 MB |

The control shows the check works: without the hook, 78 MB of real memory is
invisible to `INFO memory` and `maxmemory`. The 75 KB left after clearing is
the same in every build, including the control, so it's server-side.

**Alignment.** CRoaring allocates every bitset container with
`roaring_aligned_malloc(32, 8192)` (64 with AVX-512). croaring-rs passes that
alignment to the Rust global allocator as a `Layout`. `ValkeyAlloc` doesn't
over-allocate: it rounds the size up to a multiple of the alignment and relies
on jemalloc size classes for alignment. `S1.ALIGNPROBE`, with 2,816
allocations per alignment:

| Server malloc | align 16 | align 32 | align 64 |
|---|---|---|---|
| jemalloc 5.3.0 | 0 misaligned | 0 | 0 |
| libc (glibc) | 0 | **1,410** | **2,116** |

On libc-malloc servers, which include every ASAN/UBSAN build, the C engine
gets misaligned bitset words. That breaks Rust's `GlobalAlloc` contract and
is undefined behavior in CRoaring's SIMD paths. It ran correctly on aarch64
(NEON tolerates unaligned access). x86_64 AVX2/AVX-512 is untested. roaring-rs
never asks for more than 8-byte alignment, so it is unaffected.

**Fix (C engine, M1):** install an aligned allocator with
`croaring::configure_custom_alloc` that over-allocates from `ValkeyAlloc`
(`size + align`), aligns by hand, and keeps the header CRoaring's free needs.
This works on any server malloc, keeps exact accounting, and becomes part of
gate G3: "allocations honor the requested alignment on jemalloc and libc
servers". Also worth reporting upstream: `ValkeyAlloc` gives the same wrong
answer to any Rust type aligned above 16 bytes on a libc server.

**Early memory hint (not scored):** on this deliberately sparse dataset, with
200k single-value 64-bit buckets per build, roaring-rs used about 2× the
memory of croaring: a `BTreeMap` node plus a `RoaringBitmap` per bucket,
against CRoaring's ART. The bake-off (§16) measures this properly.

## G4: exported symbols

On aarch64, all three builds export only `RedisModule_OnLoad` and
`RedisModule_OnUnload`. CRoaring is linked in with local visibility, so there
are no `roaring_*` dynamic symbols, and it can't clash with core's CRoaring
(valkey#5344) or with another module. Check:
`spikes/s1-engines/scripts/g4_symbols.sh`.

On x86_64 the first CI run also exported
`__start_linkm2_CLIENT_CHANGED_SERVER_EVENTS_LIST`. That is the linker-generated
start of a section used by valkey-module's `linkme` registries. Since 1.90,
Rust links x86_64 linux with lld, which exports these symbols, while GNU ld on
aarch64 doesn't. It's harmless in practice, because Valkey opens modules with
`RTLD_LOCAL`, but it breaks the gate. The fix is in
`spikes/s1-engines/build.rs`, which links with
`-z start-stop-visibility=hidden` (accepted by both linkers), verified with
GNU ld on aarch64 and lld on x86_64. The module needs the same flag
(DESIGN §17).

## G5: build

Stable Rust on linux aarch64 (1.98.1 here, and 1.100.1 on the
`ubuntu-24.04-arm` runner) and on x86_64 (1.100.1 on `ubuntu-24.04`, with
AVX2 and AVX-512): both engines and all variants build. CI runs every gate on
both architectures against Valkey 9.0.8 (jemalloc), and all of them pass:

- G2: the 500k-payload differential finds no disagreement and no panic.
- G3: same numbers as here. On x86_64, croaring + hook is +63.4 MB and back
  to +75 KB after clear, and the control is +0.05 MB.
- G4: only the entry points are exported.
- S2: all five readers decode all 55 files.

CRoaring's AVX-512 paths therefore ran through G2, G3 and S2 on x86_64. This
host has no x86_64 C cross-compiler (croaring-sys compiles C) and no qemu, so
x86_64 runs only in CI. Build note: `valkey-module` runs bindgen, so builds
need libclang (`libclang-dev` / `clang-libs`).

## S2: PORTABLE64 interop fixtures

11 datasets × 5 producers (croaring, roaring-rs, pyroaring 1.2.0, Java
`Roaring64NavigableMap` and `Roaring64Bitmap` 1.6.32). After run-optimize,
**all five producers wrote byte-identical payloads for every dataset**, and
**all five readers decoded all 55 files exactly**: croaring and roaring-rs
through the validated pipeline, pyroaring, and both Java types with an
exact-consumption check. Details:
[tests/fixtures/portable64/README.md](../tests/fixtures/portable64/README.md).
Go (`roaring64`) wasn't tested because Go isn't installed here.

One related note: bitmaps built by operations, rather than loaded, can use
different containers on each engine. croaring's `add_range` creates run
containers directly, while roaring-rs creates them only on `optimize()`. Their
`RB.EXPORT` and RDB bytes can therefore differ by engine while the values stay
identical. Payloads that were loaded re-export identically. This is fine,
because the stored format is the spec's (D7) and the digest is computed over
values (§7). It does mean that byte-equal RDB files across engines is not a
property to test for.

## Follow-ups

| # | Item | When |
|---|---|---|
| F1 | C engine aligned allocator via `configure_custom_alloc`. Add the alignment check to G3, on both jemalloc and libc servers | M1 |
| F2 | ~~Confirm G3, G4 and S2 on x86_64~~ Done: all gates pass on x86_64 (AVX-512) and aarch64 in CI. Still open: alignment on a libc-malloc server on x86_64 with AVX-512, after F1 | M1 |
| F3 | Port `spikes/s1-engines/src/envelope.rs` into `src/codec.rs`. Keep the crafted matrix and the mutation differential as unit and property tests | M1 |
| F4 | Upstream reports (with the maintainer's OK): `ValkeyAlloc` alignment (valkeymodule-rs). `RoaringTreemap::deserialize_from` accepts out-of-order and duplicate buckets (roaring-rs) | After review |
| F5 | Add Go `roaring64` and 32-bit PORTABLE fixtures (shared with core `BITIMPORT` tests) | M2 |
