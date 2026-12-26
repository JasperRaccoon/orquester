//! Port of apps/daemon/src/knowledge/search/bm25.ts

/// One document field: its tokens and how much a match in it counts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bm25Field {
    pub tokens: Vec<String>,
    pub weight: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bm25Hit {
    pub key: String,
    pub score: f64,
}

/// An incremental BM25 index (field weights scale term frequency, BM25F-style). Keys are opaque strings; `search` takes an `accept`
/// predicate so visibility is applied while scoring, not after truncating.
#[derive(Clone, Debug, Default)]
pub struct Bm25Index {}
impl Bm25Index {
    pub fn new() -> Self {
        Self::default()
    }
    /// Whether the document `key` has the (tokenized) term in any field.
    pub fn contains(&self, key: &str, term: &str) -> bool {
        todo!()
    }
    /// Whether any document has the (tokenized) term.
    pub fn has(&self, term: &str) -> bool {
        todo!()
    }
    /// How many documents have the (tokenized) term.
    pub fn document_frequency(&self, term: &str) -> usize {
        todo!()
    }
    /// How many documents are indexed.
    pub fn size(&self) -> usize {
        todo!()
    }
    /// The documents that have every one of the (tokenized) terms; none for no terms.
    pub fn keys_with_all(&self, terms: &[String]) -> Vec<String> {
        todo!()
    }
    /// The term's inverse document frequency as `search` weighs it (0 for a term no document has).
    pub fn idf(&self, term: &str) -> f64 {
        todo!()
    }
    /// Indexes a document, replacing the one under `key`.
    pub fn add(&mut self, key: &str, fields: &[Bm25Field]) {
        todo!()
    }
    pub fn remove(&mut self, key: &str) {
        todo!()
    }
    /// The best documents for the query. A query term is a group of alternatives (its forms and synonyms: "phone", "iphone", "device"; TS's
    /// lone string is a group of one): a document scores the best of them, once per group.
    pub fn search(&self, query_terms: &[Vec<String>], accept: &dyn Fn(&str) -> bool, limit: usize) -> Vec<Bm25Hit> {
        todo!()
    }
}
