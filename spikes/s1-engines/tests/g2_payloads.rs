//! G2: every external payload gets bounded deserialization and structural
//! validation, and (because the stored format is engine-independent, D7) both
//! engines must accept exactly the same payloads and decode them to the same
//! set.
//!
//! Run: cargo test --release --features engine-croaring,engine-roaring -- --nocapture --test-threads 1
#![cfg(all(feature = "engine-croaring", feature = "engine-roaring"))]

use std::panic::{AssertUnwindSafe, catch_unwind};

use s1_engines::c_engine::CEngine;
use s1_engines::r_engine::REngine;
use s1_engines::{Engine, Reject, envelope};

// ---------------------------------------------------------------------------
// Hand-built payloads (RoaringFormatSpec), so malformed inputs can be precise.

#[derive(Clone)]
enum Cont {
    Array(Vec<u16>),
    /// Values, plus an optional descriptor cardinality override.
    Bitset(Vec<u16>, Option<u32>),
    /// (start, length-1) pairs, plus an optional descriptor cardinality override.
    Run(Vec<(u16, u16)>, Option<u32>),
}

impl Cont {
    fn card(&self) -> u32 {
        match self {
            Cont::Array(v) => v.len() as u32,
            Cont::Bitset(v, o) => o.unwrap_or(v.len() as u32),
            Cont::Run(r, o) => o.unwrap_or(r.iter().map(|&(_, l)| u32::from(l) + 1).sum()),
        }
    }
}

/// A 32-bit portable bitmap. `no_run_cookie` forces the 12346 layout (no run
/// flags, explicit size, always offsets).
fn p32(conts: &[(u16, Cont)], no_run_cookie: bool) -> Vec<u8> {
    let n = conts.len();
    let has_run = conts.iter().any(|(_, c)| matches!(c, Cont::Run(..)));
    let mut out = Vec::new();
    let with_offsets;
    if has_run && !no_run_cookie {
        out.extend_from_slice(&(12347u32 | ((n as u32 - 1) << 16)).to_le_bytes());
        let mut flags = vec![0u8; n.div_ceil(8)];
        for (i, (_, c)) in conts.iter().enumerate() {
            if matches!(c, Cont::Run(..)) {
                flags[i / 8] |= 1 << (i % 8);
            }
        }
        out.extend_from_slice(&flags);
        with_offsets = n >= 4;
    } else {
        out.extend_from_slice(&12346u32.to_le_bytes());
        out.extend_from_slice(&(n as u32).to_le_bytes());
        with_offsets = true;
    }
    for (k, c) in conts {
        out.extend_from_slice(&k.to_le_bytes());
        out.extend_from_slice(&((c.card().max(1) - 1) as u16).to_le_bytes());
    }
    let offsets_at = out.len();
    if with_offsets {
        out.resize(out.len() + 4 * n, 0);
    }
    for (i, (_, c)) in conts.iter().enumerate() {
        if with_offsets {
            let off = (out.len() as u32).to_le_bytes();
            out[offsets_at + 4 * i..offsets_at + 4 * i + 4].copy_from_slice(&off);
        }
        match c {
            Cont::Array(v) => v.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes())),
            Cont::Bitset(v, _) => {
                let mut words = [0u64; 1024];
                v.iter().for_each(|&x| words[usize::from(x) / 64] |= 1 << (x % 64));
                words.iter().for_each(|w| out.extend_from_slice(&w.to_le_bytes()));
            }
            Cont::Run(r, _) => {
                out.extend_from_slice(&(r.len() as u16).to_le_bytes());
                for &(s, l) in r {
                    out.extend_from_slice(&s.to_le_bytes());
                    out.extend_from_slice(&l.to_le_bytes());
                }
            }
        }
    }
    out
}

/// A PORTABLE64 payload from (high32, 32-bit bitmap bytes), with an optional
/// bucket count override.
fn p64(buckets: &[(u32, Vec<u8>)], count: Option<u64>) -> Vec<u8> {
    let mut out = count.unwrap_or(buckets.len() as u64).to_le_bytes().to_vec();
    for (h, b) in buckets {
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(b);
    }
    out
}

fn arr(v: &[u16]) -> Cont {
    Cont::Array(v.to_vec())
}
fn one(h: u32, conts: &[(u16, Cont)]) -> Vec<u8> {
    p64(&[(h, p32(conts, false))], None)
}

// ---------------------------------------------------------------------------
// Verdicts

#[derive(Debug, Clone, PartialEq, Eq)]
enum V {
    Accept(Vec<u64>),
    Reject(String),
    Panic,
}

impl V {
    fn short(&self) -> String {
        match self {
            V::Accept(v) => format!("accept ({})", v.len()),
            V::Reject(r) => format!("reject: {r}"),
            V::Panic => "**PANIC**".into(),
        }
    }
    fn accepted(&self) -> bool {
        matches!(self, V::Accept(_))
    }
}

fn reason(r: &Reject) -> String {
    match r {
        Reject::Engine(s) => s.clone(),
        Reject::TrailingBytes { consumed, len } => format!("trailing bytes ({consumed}/{len})"),
        Reject::Envelope(s) => format!("envelope: {s}"),
        Reject::Domain(m) => format!("domain: max {m:#x}"),
    }
}

fn run<E: Engine>(f: fn(&[u8]) -> Result<E, Reject>, buf: &[u8]) -> V {
    match catch_unwind(AssertUnwindSafe(|| f(buf).map(|b| b.to_vec()))) {
        Ok(Ok(v)) => V::Accept(v),
        Ok(Err(r)) => V::Reject(reason(&r)),
        Err(_) => V::Panic,
    }
}

struct Verdicts {
    c_raw: V,
    r_raw: V,
    c_val: V,
    r_val: V,
}

fn judge(buf: &[u8]) -> Verdicts {
    Verdicts {
        c_raw: run(CEngine::deserialize_engine, buf),
        r_raw: run(REngine::deserialize_engine, buf),
        c_val: run(CEngine::deserialize_validated, buf),
        r_val: run(REngine::deserialize_validated, buf),
    }
}

// ---------------------------------------------------------------------------
// Datasets for round trips and as fuzz seeds.

fn datasets() -> Vec<(&'static str, Vec<(u64, u64)>)> {
    // Inclusive ranges.
    vec![
        ("empty", vec![]),
        ("zero", vec![(0, 0)]),
        ("max63", vec![((1 << 63) - 1, (1 << 63) - 1)]),
        ("u32-boundary", vec![((1 << 32) - 2, (1 << 32) + 1)]),
        ("array", (0..100).map(|i| (i * 37, i * 37)).collect()),
        ("bitset", (0..6000).map(|i| (i * 7, i * 7)).collect()),
        ("runs", (0..50).map(|i| (i * 1000, i * 1000 + 499)).collect()),
        ("full-chunk", vec![(1 << 40, (1 << 40) + 65535)]),
        (
            "mixed-buckets",
            vec![(5, 5), (70000, 80000), (1 << 33, (1 << 33) + 10), (7 << 48, (7 << 48) + 3), ((1 << 62) + 9, (1 << 62) + 9)],
        ),
    ]
}

fn build<E: Engine>(ranges: &[(u64, u64)], optimize: bool) -> E {
    let mut b = E::new();
    for &(lo, hi) in ranges {
        b.insert_range_inclusive(lo, hi);
    }
    if optimize {
        b.run_optimize();
    }
    b
}

#[test]
fn round_trip_and_cross_engine() {
    println!("\n### Round trips (PORTABLE64)\n");
    println!("| dataset | run-optimized | croaring bytes | roaring-rs bytes | byte-identical | C→R | R→C |");
    println!("|---|---|---|---|---|---|---|");
    for (name, ranges) in datasets() {
        for opt in [false, true] {
            let c: CEngine = build(&ranges, opt);
            let r: REngine = build(&ranges, opt);
            assert_eq!(c.to_vec(), r.to_vec(), "{name}: engines built different sets");
            let cb = c.serialize_portable64();
            let rb = r.serialize_portable64();
            let c2r = REngine::deserialize_validated(&cb).map(|b| b.to_vec());
            let r2c = CEngine::deserialize_validated(&rb).map(|b| b.to_vec());
            assert_eq!(c2r.as_ref().ok(), Some(&c.to_vec()), "{name}: C→R failed: {c2r:?}");
            assert_eq!(r2c.as_ref().ok(), Some(&c.to_vec()), "{name}: R→C failed: {r2c:?}");
            for buf in [&cb, &rb] {
                let s = envelope::check_portable64(buf).expect("canonical output must pass the envelope");
                assert_eq!(s.cardinality, c.cardinality(), "{name}: envelope cardinality");
                assert_eq!(s.max, c.max(), "{name}: envelope max");
            }
            println!("| {name} | {opt} | {} | {} | {} | ok | ok |", cb.len(), rb.len(), cb == rb);
        }
    }
}

#[test]
fn crafted_matrix() {
    let runs = |n: u16| Cont::Run((0..n).map(|i| (i * 3, 0)).collect(), None);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("valid: one array value", one(0, &[(0, arr(&[1]))])),
        ("valid: empty (0 buckets)", p64(&[], None)),
        ("valid: max 2^63-1", one(0x7FFF_FFFF, &[(0xFFFF, arr(&[0xFFFF]))])),
        ("valid: run container, 2047 runs", one(0, &[(0, runs(2047))])),
        ("valid: run container, 2048 runs", one(0, &[(0, runs(2048))])),
        ("valid: 12346 cookie (no runs, offsets)", p64(&[(0, p32(&[(0, arr(&[1, 2]))], true))], None)),
        ("truncated by 1 byte", { let mut v = one(0, &[(0, arr(&[1, 2]))]); v.pop(); v }),
        ("1 trailing byte", { let mut v = one(0, &[(0, arr(&[1]))]); v.push(0); v }),
        ("bucket count 2, 1 bucket present", p64(&[(0, p32(&[(0, arr(&[1]))], false))], Some(2))),
        ("bucket count 2^32", p64(&[(0, p32(&[(0, arr(&[1]))], false))], Some(1 << 32))),
        ("buckets out of order", p64(&[(5, p32(&[(0, arr(&[1]))], false)), (3, p32(&[(0, arr(&[2]))], false))], None)),
        ("duplicate bucket key", p64(&[(3, p32(&[(0, arr(&[1]))], false)), (3, p32(&[(0, arr(&[2]))], false))], None)),
        ("lenient: empty bucket (12346, size 0)", p64(&[(0, p32(&[], true)), (1, p32(&[(0, arr(&[1]))], false))], None)),
        ("container keys out of order", one(0, &[(5, arr(&[1])), (3, arr(&[1]))])),
        ("duplicate container key", one(0, &[(3, arr(&[1])), (3, arr(&[2]))])),
        ("array not sorted", one(0, &[(0, arr(&[5, 3]))])),
        ("array duplicate value", one(0, &[(0, arr(&[3, 3]))])),
        ("bitset popcount != descriptor", one(0, &[(0, Cont::Bitset((0..5000).collect(), Some(5001)))])),
        ("run: zero runs", one(0, &[(0, Cont::Run(vec![], Some(1)))])),
        ("run: overlapping", one(0, &[(0, Cont::Run(vec![(0, 10), (5, 10)], None))])),
        ("run: adjacent (unmerged)", one(0, &[(0, Cont::Run(vec![(0, 9), (10, 9)], None))])),
        ("run: past 0xFFFF", one(0, &[(0, Cont::Run(vec![(0xFFFF, 1)], None))])),
        ("lenient: run descriptor cardinality too high", one(0, &[(0, Cont::Run(vec![(0, 9)], Some(20)))])),
        ("lenient: run descriptor cardinality too low", one(0, &[(0, Cont::Run(vec![(0, 9)], Some(5)))])),
        ("bad 32-bit cookie", { let mut v = one(0, &[(0, arr(&[1]))]); v[12] ^= 0x40; v }),
        ("12346 cookie, size 65537", p64(&[(0, { let mut b = 12346u32.to_le_bytes().to_vec(); b.extend_from_slice(&65537u32.to_le_bytes()); b })], None)),
        ("value >= 2^63", one(0x8000_0000, &[(0, arr(&[0]))])),
        ("lenient: offsets wrong (12346 cookie)", { let mut v = p64(&[(0, p32(&[(0, arr(&[1, 2]))], true))], None); let n = v.len(); v[n - 8] ^= 0xFF; v }),
    ];

    println!("\n### Crafted payloads\n");
    println!("| case | croaring (engine) | roaring-rs (engine) | croaring (validated) | roaring-rs (validated) |");
    println!("|---|---|---|---|---|");
    let mut failures = Vec::new();
    for (name, buf) in &cases {
        let v = judge(buf);
        println!("| {name} | {} | {} | {} | {} |", v.c_raw.short(), v.r_raw.short(), v.c_val.short(), v.r_val.short());
        if v.c_val.accepted() != v.r_val.accepted() || (v.c_val.accepted() && v.c_val != v.r_val) {
            failures.push(format!("{name}: validated pipelines disagree"));
        }
        if !name.starts_with("lenient") && name.starts_with("valid") != v.c_val.accepted() {
            failures.push(format!("{name}: expected {}", if name.starts_with("valid") { "accept" } else { "reject" }));
        }
        if [&v.c_raw, &v.r_raw, &v.c_val, &v.r_val].iter().any(|x| **x == V::Panic) {
            failures.push(format!("{name}: panic"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// ---------------------------------------------------------------------------
// Mutation fuzzing: random edits of valid payloads, comparing verdicts.

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(rng: &mut Rng, mut v: Vec<u8>) -> Vec<u8> {
    const INTERESTING: [u8; 8] = [0, 1, 2, 0x7F, 0x80, 0xFE, 0xFF, 0x3B];
    for _ in 0..1 + rng.below(3) {
        let len = v.len();
        match rng.below(8) {
            0 if len > 0 => { let i = rng.below(len); v[i] ^= 1 << rng.below(8); }
            1 if len > 0 => { let i = rng.below(len); v[i] = INTERESTING[rng.below(8)]; }
            2 if len > 1 => { let i = rng.below(len - 1); let x = [0u16, 1, 0xFFFF, 0x8000, 4095, 4096, 4097][rng.below(7)]; v[i..i + 2].copy_from_slice(&x.to_le_bytes()); }
            3 if len > 3 => { let i = rng.below(len - 3); let x = [0u32, 1, 2, 12346, 12347, u32::MAX, 0x8000_0000][rng.below(7)]; v[i..i + 4].copy_from_slice(&x.to_le_bytes()); }
            4 => v.truncate(rng.below(len + 1)),
            5 => { for _ in 0..1 + rng.below(4) { v.push(rng.next() as u8); } }
            6 if len > 0 => { let a = rng.below(len); let b = (a + 1 + rng.below(16)).min(len); v.drain(a..b); }
            7 if len > 0 => { let a = rng.below(len); let b = (a + 1 + rng.below(64)).min(len); let seg = v[a..b].to_vec(); let at = rng.below(len + 1); v.splice(at..at, seg); }
            _ => {}
        }
    }
    v
}

#[derive(Default)]
struct Tally {
    both_accept_same: u64,
    both_accept_differ: u64,
    only_c: u64,
    only_r: u64,
    both_reject: u64,
    panics: u64,
    examples: Vec<String>,
}

impl Tally {
    fn add(&mut self, c: &V, r: &V, buf: &[u8], label: &str) {
        let bucket = match (c, r) {
            (V::Panic, _) | (_, V::Panic) => { self.panics += 1; "panic" }
            (V::Accept(a), V::Accept(b)) if a == b => { self.both_accept_same += 1; return; }
            (V::Accept(_), V::Accept(_)) => { self.both_accept_differ += 1; "differ" }
            (V::Accept(_), _) => { self.only_c += 1; "only-croaring" }
            (_, V::Accept(_)) => { self.only_r += 1; "only-roaring-rs" }
            _ => { self.both_reject += 1; return; }
        };
        if self.examples.len() < 6 && !self.examples.iter().any(|e| e.starts_with(&format!("{label} {bucket}"))) {
            let hex: String = buf.iter().take(48).map(|b| format!("{b:02x}")).collect();
            self.examples.push(format!("{label} {bucket}: c={} r={} len={} {hex}", c.short(), r.short(), buf.len()));
        }
    }
    fn row(&self, label: &str) -> String {
        format!(
            "| {label} | {} | {} | {} | {} | {} | {} |",
            self.both_accept_same, self.both_reject, self.only_c, self.only_r, self.both_accept_differ, self.panics
        )
    }
}

#[test]
fn mutation_differential() {
    let iters: u64 = std::env::var("ITERS").ok().and_then(|s| s.parse().ok()).unwrap_or(200_000);
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    for (_, ranges) in datasets() {
        for opt in [false, true] {
            seeds.push(build::<CEngine>(&ranges, opt).serialize_portable64());
        }
    }
    // Hand-built seeds reach the 12346 layout and small multi-bucket shapes.
    seeds.push(p64(&[(0, p32(&[(0, arr(&[1, 2, 3])), (9, arr(&[4]))], true)), (7, p32(&[(1, Cont::Run(vec![(0, 9), (20, 3)], None))], false))], None));
    seeds.push(p64(&[(1, p32(&[(0, arr(&[1]))], false)), (2, p32(&[(0, arr(&[1]))], false)), (3, p32(&[(0, arr(&[1]))], false))], None));

    let mut rng = Rng(0x5EED);
    let (mut raw, mut val, mut envelope_vs_engine) = (Tally::default(), Tally::default(), 0u64);
    let (mut reser_same, mut reser_diff, mut noncanonical_out, mut lenient_in) = (0u64, 0u64, 0u64, 0u64);
    for _ in 0..iters {
        let seed = seeds[rng.below(seeds.len())].clone();
        let buf = mutate(&mut rng, seed);
        let v = judge(&buf);
        raw.add(&v.c_raw, &v.r_raw, &buf, "engine");
        val.add(&v.c_val, &v.r_val, &buf, "validated");
        // The envelope must never accept what the stricter engine refuses,
        // except for the domain check, which is applied after it.
        let env = envelope::check_portable64(&buf);
        if env.is_ok() && !v.c_raw.accepted() && !v.r_raw.accepted() {
            envelope_vs_engine += 1;
        }
        if let (V::Accept(vals), Ok(sum)) = (&v.c_val, &env) {
            assert_eq!(sum.cardinality, vals.len() as u64, "envelope cardinality");
            assert_eq!(sum.max, vals.last().copied(), "envelope max");
            if sum.empty_buckets + sum.run_card_mismatches > 0 {
                lenient_in += 1;
            }
            // Loading keeps the payload's containers, so both engines should
            // re-export the same bytes, and those bytes must be canonical.
            let cb = CEngine::deserialize_validated(&buf).unwrap().serialize_portable64();
            let rb = REngine::deserialize_validated(&buf).unwrap().serialize_portable64();
            if cb == rb { reser_same += 1 } else { reser_diff += 1 }
            for out in [&cb, &rb] {
                let o = envelope::check_portable64(out).expect("re-export must pass the envelope");
                if o.empty_buckets + o.run_card_mismatches > 0 {
                    noncanonical_out += 1;
                }
            }
        }
    }
    println!("\n### Mutation differential ({iters} payloads)\n");
    println!("| pipeline | both accept, same set | both reject | only croaring accepts | only roaring-rs accepts | both accept, different sets | panics |");
    println!("|---|---|---|---|---|---|---|");
    println!("{}", raw.row("engine only (exact size)"));
    println!("{}", val.row("validated (envelope + engine + domain)"));
    println!("\nenvelope accepted but both engines refused: {envelope_vs_engine}");
    println!("accepted payloads with a lenient shape (empty bucket / run descriptor): {lenient_in}");
    println!("re-export byte-identical across engines: {reser_same}, different: {reser_diff}; non-canonical re-exports: {noncanonical_out}");
    for e in raw.examples.iter().chain(&val.examples) {
        println!("- {e}");
    }
    assert_eq!(val.only_c + val.only_r + val.both_accept_differ + val.panics, 0, "validated pipelines must agree");
    assert_eq!(raw.panics, 0, "engines must not panic");
    assert_eq!(envelope_vs_engine, 0, "envelope must not be looser than both engines");
    assert_eq!(noncanonical_out, 0, "re-exports must be canonical");
}
