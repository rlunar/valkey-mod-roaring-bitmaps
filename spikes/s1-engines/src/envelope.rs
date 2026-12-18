//! Engine-independent strict walker for the portable formats.
//!
//! Prototype of the first half of `codec::decode_validated` (DESIGN §8). It
//! never allocates in proportion to declared sizes, and reads only what is
//! present. Its acceptance set is CRoaring's (`*_portable_deserialize_safe` +
//! `*_internal_validate` + exact size), which is also what core `BITIMPORT`
//! accepts (valkey#5344 `deserializeRoaring`). Putting it in front of either
//! engine makes both accept exactly the same payloads.
//!
//! Two non-canonical shapes are accepted because CRoaring (and so core)
//! accepts them; both are counted in [`Summary`]:
//!
//! - a run container whose descriptor cardinality disagrees with its runs (the
//!   descriptor is ignored and the runs are authoritative);
//! - an empty bucket (64-bit only). Engines must drop it on load.
//!
//! PORTABLE64 (RoaringFormatSpec, "extension for 64-bit implementations"):
//!
//! ```text
//! u64 LE   bucket count
//! repeat:  u32 LE high 32 bits (strictly increasing)
//!          32-bit portable bitmap
//! ```

const SERIAL_COOKIE_NO_RUNCONTAINER: u32 = 12346;
const SERIAL_COOKIE: u16 = 12347;
const NO_OFFSET_THRESHOLD: usize = 4;
const ARRAY_MAX: u32 = 4096;
const BITSET_BYTES: usize = 8192;

/// What a valid payload contains, without materializing it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub buckets: u64,
    pub containers: u64,
    pub cardinality: u64,
    pub max_runs_in_container: u32,
    pub max: Option<u64>,
    /// Run containers whose descriptor cardinality was wrong (ignored).
    pub run_card_mismatches: u64,
    /// Empty 64-bit buckets (dropped on load).
    pub empty_buckets: u64,
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize, what: &str) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        match end {
            Some(end) => {
                let s = &self.buf[self.pos..end];
                self.pos = end;
                Ok(s)
            }
            None => Err(format!("truncated {what} at byte {}", self.pos)),
        }
    }
    fn u16(&mut self, what: &str) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2, what)?.try_into().unwrap()))
    }
    fn u32(&mut self, what: &str) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4, what)?.try_into().unwrap()))
    }
    fn u64(&mut self, what: &str) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8, what)?.try_into().unwrap()))
    }
}

/// Walk a PORTABLE64 payload. `Ok` means every structural rule holds and the
/// payload is consumed exactly.
pub fn check_portable64(buf: &[u8]) -> Result<Summary, String> {
    let mut r = Reader { buf, pos: 0 };
    let buckets = r.u64("bucket count")?;
    // The smallest bucket is 15 bytes: high (4) + run cookie (4) + run flags (1)
    // + descriptor (4) + one array value (2).
    if buckets > u64::from(u32::MAX) || buckets > (buf.len() as u64 - 8) / 15 {
        return Err(format!("bucket count {buckets} impossible for {} bytes", buf.len()));
    }
    let mut s = Summary { buckets, ..Summary::default() };
    let mut prev_high: Option<u32> = None;
    for _ in 0..buckets {
        let high = r.u32("bucket key")?;
        if prev_high.is_some_and(|p| high <= p) {
            return Err(format!("bucket keys not strictly increasing at {high:#x}"));
        }
        prev_high = Some(high);
        let b = walk32(&mut r)?;
        if b.containers == 0 {
            s.empty_buckets += 1;
            continue;
        }
        s.run_card_mismatches += b.run_card_mismatches;
        s.containers += b.containers;
        s.cardinality += b.cardinality;
        s.max_runs_in_container = s.max_runs_in_container.max(b.max_runs_in_container);
        s.max = b.max.map(|lo| (u64::from(high) << 32) | lo);
    }
    if r.pos != buf.len() {
        return Err(format!("{} trailing bytes", buf.len() - r.pos));
    }
    Ok(s)
}

/// Walk a 32-bit PORTABLE payload (the format of core `BITIMPORT`).
pub fn check_portable32(buf: &[u8]) -> Result<Summary, String> {
    let mut r = Reader { buf, pos: 0 };
    let s = walk32(&mut r)?;
    if r.pos != buf.len() {
        return Err(format!("{} trailing bytes", buf.len() - r.pos));
    }
    Ok(s)
}

fn walk32(r: &mut Reader<'_>) -> Result<Summary, String> {
    let cookie = r.u32("cookie")?;
    let (size, has_runs, has_offsets) = if cookie == SERIAL_COOKIE_NO_RUNCONTAINER {
        let size = r.u32("container count")? as usize;
        (size, false, true)
    } else if cookie as u16 == SERIAL_COOKIE {
        let size = (cookie >> 16) as usize + 1;
        (size, true, size >= NO_OFFSET_THRESHOLD)
    } else {
        return Err(format!("bad cookie {cookie:#x}"));
    };
    if size > 1 << 16 {
        return Err(format!("container count {size} > 65536"));
    }
    let run_flags = if has_runs { r.take(size.div_ceil(8), "run flags")? } else { &[][..] };
    let descriptors = r.take(size * 4, "descriptors")?;
    if has_offsets {
        // Offsets are redundant for in-memory loading; both engines ignore them.
        r.take(size * 4, "offsets")?;
    }

    let mut s = Summary { buckets: 1, containers: size as u64, ..Summary::default() };
    let mut prev_key: Option<u16> = None;
    for i in 0..size {
        let key = u16::from_le_bytes([descriptors[4 * i], descriptors[4 * i + 1]]);
        let card = u32::from(u16::from_le_bytes([descriptors[4 * i + 2], descriptors[4 * i + 3]])) + 1;
        if prev_key.is_some_and(|p| key <= p) {
            return Err(format!("container keys not strictly increasing at {key:#x}"));
        }
        prev_key = Some(key);
        let is_run = has_runs && run_flags[i / 8] & (1 << (i % 8)) != 0;
        // (largest low 16 bits, actual cardinality)
        let (last, actual): (u16, u32) = if is_run {
            let n = r.u16("run count")?;
            if n == 0 {
                return Err("run container with zero runs".into());
            }
            let runs = r.take(usize::from(n) * 4, "runs")?;
            let mut prev_end: Option<u32> = None; // exclusive end of previous run
            let mut run_card: u32 = 0;
            let mut end_incl = 0u32;
            for c in runs.chunks_exact(4) {
                let start = u32::from(u16::from_le_bytes([c[0], c[1]]));
                let len = u32::from(u16::from_le_bytes([c[2], c[3]]));
                end_incl = start + len;
                if end_incl > 0xFFFF {
                    return Err("run past end of container".into());
                }
                if prev_end.is_some_and(|p| start <= p) {
                    // start < p overlaps, start == p is adjacent (should be merged).
                    return Err("runs overlap or touch".into());
                }
                prev_end = Some(end_incl + 1);
                run_card += len + 1;
            }
            if run_card != card {
                s.run_card_mismatches += 1;
            }
            s.max_runs_in_container = s.max_runs_in_container.max(u32::from(n));
            (end_incl as u16, run_card)
        } else if card <= ARRAY_MAX {
            let vals = r.take(card as usize * 2, "array")?;
            let mut prev: Option<u16> = None;
            for c in vals.chunks_exact(2) {
                let v = u16::from_le_bytes([c[0], c[1]]);
                if prev.is_some_and(|p| v <= p) {
                    return Err("array values not strictly increasing".into());
                }
                prev = Some(v);
            }
            (prev.expect("card >= 1"), card)
        } else {
            let words = r.take(BITSET_BYTES, "bitset")?;
            let mut pop = 0u32;
            let mut hi_word = 0usize;
            for (w, c) in words.chunks_exact(8).enumerate() {
                let x = u64::from_le_bytes(c.try_into().unwrap());
                pop += x.count_ones();
                if x != 0 {
                    hi_word = w;
                }
            }
            if pop != card {
                return Err(format!("bitset popcount {pop} != descriptor {card}"));
            }
            let x = u64::from_le_bytes(words[hi_word * 8..hi_word * 8 + 8].try_into().unwrap());
            ((hi_word * 64 + 63 - x.leading_zeros() as usize) as u16, card)
        };
        s.cardinality += u64::from(actual);
        s.max = Some((u64::from(key) << 16) | u64::from(last));
    }
    Ok(s)
}
