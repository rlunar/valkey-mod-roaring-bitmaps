//! M0 spike S1. Checks the two candidate Roaring engines against the
//! bake-off gates G2-G5 (DESIGN §16.1) before any module code is written.
//!
//! - [`Engine`]: the smallest slice of the planned `RoaringEngine` trait that
//!   the gates need.
//! - [`envelope`]: an engine-independent strict walker for PORTABLE64 payloads,
//!   a prototype of `codec::decode_validated` (DESIGN §8).
//! - `module` (only when exactly one engine is enabled): a throwaway Valkey
//!   module used to measure allocator routing (G3) and exported symbols (G4).

pub mod envelope;

/// Why a payload was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// The engine's own safe deserializer refused it.
    Engine(String),
    /// The engine accepted a prefix but bytes were left over (DESIGN §8.1).
    TrailingBytes { consumed: usize, len: usize },
    /// The engine-independent envelope walker refused it.
    Envelope(String),
    /// A value is at or above 2^63 (DESIGN §8.4).
    Domain(u64),
}

/// The slice of the planned `RoaringEngine` trait needed by the gates.
pub trait Engine: Sized {
    const NAME: &'static str;

    fn new() -> Self;
    fn insert(&mut self, v: u64);
    fn insert_range_inclusive(&mut self, lo: u64, hi: u64);
    fn cardinality(&self) -> u64;
    fn max(&self) -> Option<u64>;
    fn run_optimize(&mut self);
    fn to_vec(&self) -> Vec<u64>;
    fn serialize_portable64(&self) -> Vec<u8>;

    /// The engine's own safe deserialize path, plus the exact-size check
    /// (DESIGN §8 steps 1-3 as originally written). No extra validation.
    fn deserialize_engine(buf: &[u8]) -> Result<Self, Reject>;

    /// The full planned pipeline: envelope walk, engine deserialize, domain.
    fn deserialize_validated(buf: &[u8]) -> Result<Self, Reject> {
        envelope::check_portable64(buf).map_err(Reject::Envelope)?;
        let b = Self::deserialize_engine(buf)?;
        match b.max() {
            Some(m) if m >= 1 << 63 => Err(Reject::Domain(m)),
            _ => Ok(b),
        }
    }
}

#[cfg(feature = "engine-croaring")]
pub mod c_engine {
    use super::{Engine, Reject};
    use croaring::{Bitmap64, Portable, bitmap64::Deserializer};

    /// C engine: CRoaring `roaring64_bitmap_t` (ART of 48-bit prefixes).
    pub struct CEngine(pub Bitmap64);

    impl Engine for CEngine {
        const NAME: &'static str = "croaring";

        fn new() -> Self {
            CEngine(Bitmap64::new())
        }
        fn insert(&mut self, v: u64) {
            self.0.add(v);
        }
        fn insert_range_inclusive(&mut self, lo: u64, hi: u64) {
            self.0.add_range(lo..=hi);
        }
        fn cardinality(&self) -> u64 {
            self.0.cardinality()
        }
        fn max(&self) -> Option<u64> {
            self.0.maximum()
        }
        fn run_optimize(&mut self) {
            self.0.run_optimize();
        }
        fn to_vec(&self) -> Vec<u64> {
            self.0.iter().collect()
        }
        fn serialize_portable64(&self) -> Vec<u8> {
            self.0.serialize::<Portable>()
        }
        fn deserialize_engine(buf: &[u8]) -> Result<Self, Reject> {
            // try_deserialize = roaring64_bitmap_portable_deserialize_safe
            // followed by roaring64_bitmap_internal_validate.
            let b = Bitmap64::try_deserialize::<Portable>(buf)
                .ok_or_else(|| Reject::Engine("try_deserialize returned None".into()))?;
            let consumed = <Portable as Deserializer>::find_end(buf).map_or(0, |n| n.get());
            if consumed != buf.len() {
                return Err(Reject::TrailingBytes { consumed, len: buf.len() });
            }
            Ok(CEngine(b))
        }
    }
}

#[cfg(feature = "engine-roaring")]
pub mod r_engine {
    use super::{Engine, Reject};
    use roaring::RoaringTreemap;

    /// Rust engine: roaring-rs `RoaringTreemap` (BTreeMap of 32-bit bitmaps).
    pub struct REngine(pub RoaringTreemap);

    impl Engine for REngine {
        const NAME: &'static str = "roaring-rs";

        fn new() -> Self {
            REngine(RoaringTreemap::new())
        }
        fn insert(&mut self, v: u64) {
            self.0.insert(v);
        }
        fn insert_range_inclusive(&mut self, lo: u64, hi: u64) {
            self.0.insert_range(lo..=hi);
        }
        fn cardinality(&self) -> u64 {
            self.0.len()
        }
        fn max(&self) -> Option<u64> {
            self.0.max()
        }
        fn run_optimize(&mut self) {
            self.0.optimize();
        }
        fn to_vec(&self) -> Vec<u64> {
            self.0.iter().collect()
        }
        fn serialize_portable64(&self) -> Vec<u8> {
            let mut out = Vec::with_capacity(self.0.serialized_size());
            self.0.serialize_into(&mut out).expect("Vec writes cannot fail");
            out
        }
        fn deserialize_engine(buf: &[u8]) -> Result<Self, Reject> {
            let mut rest = buf;
            let b = RoaringTreemap::deserialize_from(&mut rest)
                .map_err(|e| Reject::Engine(e.to_string()))?;
            if !rest.is_empty() {
                return Err(Reject::TrailingBytes { consumed: buf.len() - rest.len(), len: buf.len() });
            }
            // An empty bucket in the payload becomes an empty inner bitmap,
            // which RoaringTreemap itself never creates. Drop it.
            if b.bitmaps().any(|(_, bm)| bm.is_empty()) {
                let kept = b.bitmaps().filter(|(_, bm)| !bm.is_empty()).map(|(h, bm)| (h, bm.clone()));
                return Ok(REngine(RoaringTreemap::from_bitmaps(kept)));
            }
            Ok(REngine(b))
        }
    }
}

#[cfg(any(
    all(feature = "engine-croaring", not(feature = "engine-roaring")),
    all(feature = "engine-roaring", not(feature = "engine-croaring"))
))]
mod module;
