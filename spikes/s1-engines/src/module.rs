//! Throwaway Valkey module for G3 (allocator routing) and G4 (symbols).
//!
//! Bitmaps live in a process-global store rather than in keys, so the spike
//! needs no data type. Commands:
//!
//! - `S1.ENGINE` → engine name and whether the CRoaring allocator hook is on
//! - `S1.BUILD n seed` → build a bitmap of `n` pseudo-random values in a few
//!   64-bit clusters (array, bitset and run containers). Replies with its
//!   PORTABLE64 size
//! - `S1.IMPORT payload` → validated deserialize (§8 prototype), keep it
//! - `S1.EXPORT i` → PORTABLE64 bytes of bitmap `i`
//! - `S1.CLEAR` → drop every bitmap, reply with how many

use std::sync::Mutex;

use valkey_module::alloc::ValkeyAlloc;
use valkey_module::{Context, Status, ValkeyError, ValkeyResult, ValkeyString, ValkeyValue, valkey_module};

use crate::Engine;

#[cfg(feature = "engine-croaring")]
type E = crate::c_engine::CEngine;
#[cfg(feature = "engine-roaring")]
type E = crate::r_engine::REngine;

static STORE: Mutex<Vec<E>> = Mutex::new(Vec::new());

fn store() -> std::sync::MutexGuard<'static, Vec<E>> {
    STORE.lock().unwrap_or_else(|p| p.into_inner())
}

fn init(_ctx: &Context, _args: &[ValkeyString]) -> Status {
    #[cfg(all(feature = "engine-croaring", not(feature = "no-alloc-hook")))]
    // SAFETY: called once at load, before any CRoaring object exists, on the
    // main thread.
    unsafe {
        croaring::configure_rust_alloc();
    }
    Status::Ok
}

fn engine(_ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    let hook = cfg!(all(feature = "engine-croaring", not(feature = "no-alloc-hook")));
    Ok(format!("{} alloc-hook={}", E::NAME, if cfg!(feature = "engine-croaring") { hook.to_string() } else { "n/a".into() }).into())
}

/// splitmix64, so the spike needs no rand dependency.
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn build(n: u64, seed: u64) -> E {
    let mut st = seed;
    let mut b = E::new();
    // Thirds: sparse random (arrays), dense window (bitsets), long runs.
    for _ in 0..n / 3 {
        b.insert((next(&mut st) >> 1) & !((1u64 << 20) - 1) | (next(&mut st) & 0xFFFFF));
    }
    let dense_base = 1u64 << 40;
    for _ in 0..n / 3 {
        b.insert(dense_base + (next(&mut st) % (n / 3 * 2).max(1)));
    }
    let mut v = 1u64 << 50;
    let mut left = n / 3;
    while left > 0 {
        let len = (next(&mut st) % 5000 + 1).min(left);
        b.insert_range_inclusive(v, v + len - 1);
        v += len + 1 + next(&mut st) % 100_000;
        left -= len;
    }
    b.run_optimize();
    b
}

fn s1_build(_ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    if args.len() != 3 {
        return Err(ValkeyError::WrongArity);
    }
    let n = args[1].parse_unsigned_integer()?;
    let seed = args[2].parse_unsigned_integer()?;
    let b = build(n, seed);
    let size = b.serialize_portable64().len() as i64;
    store().push(b);
    Ok(ValkeyValue::Integer(size))
}

fn s1_import(_ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    if args.len() != 2 {
        return Err(ValkeyError::WrongArity);
    }
    match E::deserialize_validated(args[1].as_slice()) {
        Ok(b) => {
            let card = b.cardinality() as i64;
            store().push(b);
            Ok(ValkeyValue::Integer(card))
        }
        Err(e) => Err(ValkeyError::String(format!("ERR invalid Roaring bitmap payload ({e:?})"))),
    }
}

fn s1_export(_ctx: &Context, args: Vec<ValkeyString>) -> ValkeyResult {
    if args.len() != 2 {
        return Err(ValkeyError::WrongArity);
    }
    let i = args[1].parse_unsigned_integer()? as usize;
    let s = store();
    let b = s.get(i).ok_or(ValkeyError::Str("ERR no such bitmap"))?;
    Ok(ValkeyValue::StringBuffer(b.serialize_portable64()))
}

/// Allocate through the global allocator (ValkeyAlloc) with over-aligned
/// layouts, as croaring's aligned_malloc does for bitset words, and count
/// pointers that miss the requested alignment.
fn s1_alignprobe(_ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    use std::alloc::{Layout, alloc, dealloc};
    let mut out = Vec::new();
    for align in [16usize, 32, 64] {
        let (mut total, mut bad) = (0i64, 0i64);
        for size in (1..=40).map(|k| k * 24).chain([8192 + 32, 8192 + 64, 8192 + 128, 20000]) {
            let layout = Layout::from_size_align(size, align).unwrap();
            let ptrs: Vec<*mut u8> = (0..64).map(|_| unsafe { alloc(layout) }).collect();
            for &p in &ptrs {
                total += 1;
                if p as usize % align != 0 {
                    bad += 1;
                }
                unsafe { dealloc(p, layout) };
            }
        }
        out.push(ValkeyValue::SimpleString(format!("align={align} allocations={total} misaligned={bad}")));
    }
    Ok(ValkeyValue::Array(out))
}

fn s1_clear(_ctx: &Context, _args: Vec<ValkeyString>) -> ValkeyResult {
    let old = std::mem::take(&mut *store());
    let n = old.len() as i64;
    drop(old);
    Ok(ValkeyValue::Integer(n))
}

valkey_module! {
    name: "s1engines",
    version: 1,
    allocator: (ValkeyAlloc, ValkeyAlloc),
    data_types: [],
    init: init,
    commands: [
        ["s1.engine", engine, "readonly", 0, 0, 0],
        ["s1.build", s1_build, "write", 0, 0, 0],
        ["s1.import", s1_import, "write", 0, 0, 0],
        ["s1.export", s1_export, "readonly", 0, 0, 0],
        ["s1.clear", s1_clear, "write", 0, 0, 0],
        ["s1.alignprobe", s1_alignprobe, "readonly", 0, 0, 0],
    ],
}
