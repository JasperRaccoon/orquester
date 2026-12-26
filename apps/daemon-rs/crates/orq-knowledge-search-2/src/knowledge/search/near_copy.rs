//! Port of apps/daemon/src/knowledge/search/near-copy.ts
//!
//! Whether two entries are near-copies of each other (a repost, a lightly edited copy), by their text: the Jaccard resemblance of their word
//! 3-shingles. Meaning alone cannot tell a repost from another guide on the same topic: multilingual-e5 scores two different TikTok setup guides
//! 0.95, as close as a repost. Possible duplicates and near-duplicates on save need both.
//!
//! Calibrated on the retrieval eval corpus (its two reposts: 0.63 and 0.71; any other two entries at most 0.02) and on 126 real entries (2,154
//! pairs at cosine ≥ 0.90, none a repost: at most 0.24, a hub that quotes a claims audit at length). 0.45 sits between them.
use indexmap::IndexSet;

/// Words per shingle.
const SHINGLE_WORDS: usize = 3;
/// The resemblance from which two texts are near-copies.
pub const NEAR_COPY_MIN_RESEMBLANCE: f64 = 0.45;

/// A text's word 3-shingles: lowercased, accents and punctuation aside (a text under 3 words is one shingle).
pub fn shingles(text: &str) -> IndexSet<String> {
    todo!()
}

/// |A ∩ B| / |A ∪ B| of two shingle sets (0 when either is empty).
pub fn resemblance(a: &IndexSet<String>, b: &IndexSet<String>) -> f64 {
    todo!()
}
