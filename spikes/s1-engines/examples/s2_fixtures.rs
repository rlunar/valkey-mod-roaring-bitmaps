//! M0 spike S2: PORTABLE64 fixtures, Rust producers and reader.
//!
//!   write  DIR   build every DIR/datasets/*.ranges with both engines,
//!                run-optimize, write DIR/bin/<dataset>.{croaring,roaring-rs}.bin
//!   verify DIR   decode every DIR/bin/*.bin (any producer) with both engines
//!                through the validated pipeline and compare with its dataset
//!
//! cargo run --release --features engine-croaring,engine-roaring --example s2_fixtures -- write ../../tests/fixtures/portable64

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use s1_engines::c_engine::CEngine;
use s1_engines::r_engine::REngine;
use s1_engines::{Engine, envelope};

fn ranges(path: &Path) -> Vec<(u64, u64)> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut it = l.split_whitespace().map(|t| t.parse::<u64>().unwrap());
            let lo = it.next().unwrap();
            (lo, it.next().unwrap_or(lo))
        })
        .collect()
}

fn build<E: Engine>(r: &[(u64, u64)]) -> E {
    let mut b = E::new();
    r.iter().for_each(|&(lo, hi)| b.insert_range_inclusive(lo, hi));
    b.run_optimize();
    b
}

/// The set as canonical inclusive ranges.
fn to_ranges(vals: &[u64]) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for &v in vals {
        match out.last_mut() {
            Some((_, hi)) if *hi + 1 == v => *hi = v,
            _ => out.push((v, v)),
        }
    }
    out
}

fn datasets(dir: &Path) -> BTreeMap<String, Vec<(u64, u64)>> {
    let mut m = BTreeMap::new();
    for e in fs::read_dir(dir.join("datasets")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "ranges") {
            m.insert(p.file_stem().unwrap().to_string_lossy().into_owned(), ranges(&p));
        }
    }
    m
}

fn write(dir: &Path) {
    fs::create_dir_all(dir.join("bin")).unwrap();
    for (name, r) in datasets(dir) {
        let c = build::<CEngine>(&r).serialize_portable64();
        let rs = build::<REngine>(&r).serialize_portable64();
        fs::write(dir.join(format!("bin/{name}.croaring.bin")), &c).unwrap();
        fs::write(dir.join(format!("bin/{name}.roaring-rs.bin")), &rs).unwrap();
        println!("{name}: croaring {} bytes, roaring-rs {} bytes", c.len(), rs.len());
    }
}

fn verify(dir: &Path) -> bool {
    let sets = datasets(dir);
    let mut ok = true;
    let mut sizes: BTreeMap<String, BTreeMap<String, (usize, bool)>> = BTreeMap::new();
    let mut files: Vec<_> = fs::read_dir(dir.join("bin")).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    for p in files {
        let fname = p.file_name().unwrap().to_string_lossy().into_owned();
        let Some((dataset, producer)) = fname.strip_suffix(".bin").and_then(|s| s.split_once('.')) else { continue };
        let buf = fs::read(&p).unwrap();
        let want = &sets[dataset];
        let env = envelope::check_portable64(&buf);
        let lenient = env.as_ref().is_ok_and(|s| s.empty_buckets + s.run_card_mismatches > 0);
        for (reader, got) in [
            ("croaring", CEngine::deserialize_validated(&buf).map(|b| b.to_vec())),
            ("roaring-rs", REngine::deserialize_validated(&buf).map(|b| b.to_vec())),
        ] {
            match got {
                Ok(v) if to_ranges(&v) == *want => {}
                Ok(v) => { ok = false; println!("FAIL {reader} <- {fname}: {} values, want {}", v.len(), want.iter().map(|(l, h)| h - l + 1).sum::<u64>()) }
                Err(e) => { ok = false; println!("FAIL {reader} <- {fname}: {e:?}") }
            }
        }
        if lenient {
            println!("NOTE {fname}: non-canonical shape {:?}", env.unwrap());
        }
        sizes.entry(dataset.to_string()).or_default().insert(producer.to_string(), (buf.len(), lenient));
    }
    let producers: Vec<String> = {
        let mut v: Vec<_> = sizes.values().flat_map(|m| m.keys().cloned()).collect();
        v.sort();
        v.dedup();
        v
    };
    println!("\n| dataset | {} |", producers.join(" | "));
    println!("|---|{}", "---|".repeat(producers.len()));
    for (d, m) in &sizes {
        let cells: Vec<String> = producers.iter().map(|p| m.get(p).map_or("—".into(), |(n, l)| format!("{n}{}", if *l { " ⚠" } else { "" }))).collect();
        println!("| {d} | {} |", cells.join(" | "));
    }
    // Byte identity per dataset across producers.
    println!();
    for (d, _) in &sizes {
        let mut groups: BTreeMap<Vec<u8>, Vec<String>> = BTreeMap::new();
        for p in &producers {
            if let Ok(b) = fs::read(dir.join(format!("bin/{d}.{p}.bin"))) {
                groups.entry(b).or_default().push(p.clone());
            }
        }
        if groups.len() > 1 {
            let g: Vec<String> = groups.values().map(|v| v.join("=")).collect();
            println!("bytes differ for {d}: {}", g.join(" / "));
        }
    }
    println!("\n{}", if ok { "verify: all OK" } else { "verify: FAILURES" });
    ok
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let dir = Path::new(args.get(2).map_or(".", String::as_str));
    match args.get(1).map(String::as_str) {
        Some("write") => { write(dir); ExitCode::SUCCESS }
        Some("verify") => if verify(dir) { ExitCode::SUCCESS } else { ExitCode::FAILURE },
        _ => { eprintln!("usage: s2_fixtures write|verify DIR"); ExitCode::from(2) }
    }
}
