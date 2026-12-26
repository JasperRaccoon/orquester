//! Port of apps/daemon/src/knowledge/store/normalize.ts
use std::collections::HashSet;

/// The body as hashed for dedup and the embedding cache: NFC, trimmed, every whitespace run collapsed to one space. The stored body stays
/// verbatim.
pub fn normalize_knowledge_body(body: &str) -> String {
    todo!()
}

/// sha256 hex of [`normalize_knowledge_body`].
pub fn knowledge_content_hash(body: &str) -> String {
    todo!()
}

/// The URL as compared for dedup: https, lowercase host without `www.`, `twitter.com` ≡ `x.com` (and an X post's path reduced to its status
/// id), tracking parameters and the fragment dropped, the remaining parameters sorted, no trailing slash. `None` when it is not an http(s)
/// URL.
pub fn normalize_knowledge_url(raw: &str) -> Option<String> {
    todo!()
}

/// Near-identical: shingle Jaccard at least this (and so lengths within the same ratio).
pub const NEAR_DUPLICATE_JACCARD: f64 = 0.9;
const MINHASH_SIZE: usize = 64;

/// The body's word 3-shingles, hashed (the words themselves for a body under three words).
pub fn knowledge_shingles(body: &str) -> HashSet<u32> {
    todo!()
}

/// Shared over all; 1 for two empty sets.
pub fn jaccard(a: &HashSet<u32>, b: &HashSet<u32>) -> f64 {
    todo!()
}

/// A compact, deterministic fingerprint of a body kept in memory for every entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeTextSignature {
    pub shingle_count: usize,
    pub minhash: Box<[u32; MINHASH_SIZE]>,
}

/// The signature of a body's [`knowledge_shingles`].
pub fn knowledge_text_signature(shingles: &HashSet<u32>) -> KnowledgeTextSignature {
    todo!()
}

/// Whether two signatures may be near-identical: similar sizes (Jaccard ≥ t implies a size ratio ≥ t) and a MinHash estimate high enough to
/// be worth the exact comparison.
pub fn may_be_near_duplicate(a: &KnowledgeTextSignature, b: &KnowledgeTextSignature) -> bool {
    todo!()
}
