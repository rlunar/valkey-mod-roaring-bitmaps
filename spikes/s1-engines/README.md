# M0 spike S1: engine gates

Throwaway code that checks both candidate engines against the bake-off gates
(DESIGN §16.1) before M1. Results and conclusions: [docs/M0-RESULTS.md](../../docs/M0-RESULTS.md).
Nothing here is module code. M1 starts fresh at the repo root and keeps only
the ideas (and `spikes/s1-engines/src/envelope.rs`, as the start of
`src/codec.rs`).

Paths below are relative to the repository root. Run the commands from
`spikes/s1-engines/`.

| Gate | How | Command |
|---|---|---|
| G2 payloads | `spikes/s1-engines/tests/g2_payloads.rs`: crafted-payload matrix, mutation differential between engines, round trips | `cargo test --release --features engine-croaring,engine-roaring -- --nocapture --test-threads 1` (`ITERS=3000000` for a longer run) |
| G3 allocator | `spikes/s1-engines/scripts/g3_alloc.sh`: test module in a loopback-only `valkey-server`: `used_memory` vs bitmap size, back to baseline after clear, negative control without the CRoaring hook. `S1.ALIGNPROBE` checks over-aligned allocations | `scripts/g3_alloc.sh name=path.so ...` (`VALKEY_SERVER=` picks the server binary) |
| G4 symbols | `spikes/s1-engines/scripts/g4_symbols.sh`: `nm -D --defined-only` | `scripts/g4_symbols.sh path.so ...` |
| G5 build | stable Rust, linux aarch64 here, x86_64 in CI | `.github/workflows/m0-spike.yml` |
| S2 fixtures | `spikes/s1-engines/examples/s2_fixtures.rs`: Rust producers/readers for `tests/fixtures/portable64/` | `cargo run --release --features engine-croaring,engine-roaring --example s2_fixtures -- write\|verify ../../tests/fixtures/portable64` |

Module builds (exactly one engine each):

```sh
cargo build --release --features engine-croaring                --target-dir target/c
cargo build --release --features engine-croaring,no-alloc-hook  --target-dir target/cnohook
cargo build --release --features engine-roaring                 --target-dir target/r
```

**Build dependency:** `valkey-module` runs bindgen, which needs libclang. On
Amazon Linux 2023: `sudo dnf install clang-libs`. Without the `clang` binary,
bindgen can't find clang's own headers, so also
`export BINDGEN_EXTRA_CLANG_ARGS=-I/usr/lib64/clang/15/include`.
