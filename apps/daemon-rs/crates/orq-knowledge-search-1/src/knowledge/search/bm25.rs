//! Port of apps/daemon/src/knowledge/search/bm25.ts
use indexmap::{IndexMap, IndexSet};
use rt::{sort, str16};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const K1: f64 = 1.2;
const B: f64 = 0.75;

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

/// An indexed document.
#[derive(Clone, Debug)]
struct Doc {
    key: Rc<str>,
    length: f64,
    /// Its distinct terms.
    terms: Vec<Rc<str>>,
}

/// An incremental BM25 index (field weights scale term frequency, BM25F-style). Keys are opaque strings; `search` takes an `accept`
/// predicate so visibility is applied while scoring, not after truncating.
#[derive(Clone, Debug, Default)]
pub struct Bm25Index {
    /// Term → its documents (their slots in `docs`) → weighted term frequency.
    postings: HashMap<Rc<str>, IndexMap<usize, f64>>,
    /// Key → slot.
    slots: HashMap<Rc<str>, usize>,
    /// By slot; `None`: free.
    docs: Vec<Option<Doc>>,
    free: Vec<usize>,
    total_length: f64,
}
impl Bm25Index {
    pub fn new() -> Self {
        Self::default()
    }
    /// Whether the document `key` has the (tokenized) term in any field.
    pub fn contains(&self, key: &str, term: &str) -> bool {
        self.slots.get(key).is_some_and(|slot| self.postings.get(term).is_some_and(|posting| posting.contains_key(slot)))
    }
    /// Whether any document has the (tokenized) term.
    pub fn has(&self, term: &str) -> bool {
        self.postings.contains_key(term)
    }
    /// How many documents have the (tokenized) term.
    pub fn document_frequency(&self, term: &str) -> usize {
        self.postings.get(term).map_or(0, IndexMap::len)
    }
    /// How many documents are indexed.
    pub fn size(&self) -> usize {
        self.slots.len()
    }
    /// The documents that have every one of the (tokenized) terms; none for no terms.
    pub fn keys_with_all(&self, terms: &[String]) -> Vec<String> {
        let terms: IndexSet<&String> = terms.iter().collect();
        let Some(mut lists) = terms.iter().map(|term| self.postings.get(term.as_str())).collect::<Option<Vec<_>>>() else { return Vec::new() };
        lists.sort_by_key(|list| list.len());
        let Some((first, rest)) = lists.split_first() else { return Vec::new() };
        let all = first.keys().filter(|slot| rest.iter().all(|list| list.contains_key(*slot)));
        all.filter_map(|slot| self.docs[*slot].as_ref()).map(|doc| doc.key.to_string()).collect()
    }
    /// The term's inverse document frequency as `search` weighs it (0 for a term no document has).
    pub fn idf(&self, term: &str) -> f64 {
        match self.document_frequency(term) {
            0 => 0.0,
            df => self.idf_of(df),
        }
    }
    fn idf_of(&self, document_frequency: usize) -> f64 {
        let df = document_frequency as f64;
        (1.0 + (self.size() as f64 - df + 0.5) / (df + 0.5)).ln()
    }
    /// Indexes a document, replacing the one under `key`.
    pub fn add(&mut self, key: &str, fields: &[Bm25Field]) {
        self.remove(key);
        let mut tf: IndexMap<&str, f64> = IndexMap::new();
        let mut length = 0.0;
        for field in fields {
            for token in &field.tokens {
                *tf.entry(token).or_default() += field.weight;
                length += field.weight;
            }
        }
        let slot = self.free.pop().unwrap_or(self.docs.len());
        let mut terms = Vec::with_capacity(tf.len());
        for (term, freq) in tf {
            let term = self.postings.get_key_value(term).map_or_else(|| Rc::from(term), |(known, _)| known.clone());
            self.postings.entry(term.clone()).or_default().insert(slot, freq);
            terms.push(term);
        }
        let key: Rc<str> = key.into();
        let doc = Some(Doc { key: key.clone(), length, terms });
        match self.docs.get_mut(slot) {
            Some(free) => *free = doc,
            None => self.docs.push(doc),
        }
        self.slots.insert(key, slot);
        self.total_length += length;
    }
    pub fn remove(&mut self, key: &str) {
        let Some(slot) = self.slots.remove(key) else { return };
        let Some(doc) = self.docs[slot].take() else { return };
        for term in &doc.terms {
            if let Some(posting) = self.postings.get_mut(term) {
                posting.shift_remove(&slot);
                if posting.is_empty() {
                    self.postings.remove(term);
                }
            }
        }
        self.free.push(slot);
        self.total_length -= doc.length;
    }
    /// The best documents for the query. A query term is a group of alternatives (its forms and synonyms: "phone", "iphone", "device"; TS's
    /// lone string is a group of one): a document scores the best of them, once per group.
    pub fn search(&self, query_terms: &[Vec<String>], accept: &dyn Fn(&str) -> bool, limit: usize) -> Vec<Bm25Hit> {
        let n = self.size();
        if n == 0 || query_terms.is_empty() || limit == 0 {
            return Vec::new();
        }
        let avg = self.total_length / n as f64;
        let avg = if avg == 0.0 { 1.0 } else { avg };
        // By slot: the score so far, the best of the group at hand, and what `accept` said.
        let mut scores = vec![0.0; self.docs.len()];
        let mut best = vec![0.0; self.docs.len()];
        let mut accepted: Vec<Option<bool>> = vec![None; self.docs.len()];
        let mut hits: IndexSet<usize> = IndexSet::new();
        let mut held: Vec<usize> = Vec::new();
        let mut seen: HashSet<Vec<&str>> = HashSet::new();
        for group in query_terms {
            let alternatives: Vec<&str> = group.iter().map(String::as_str).collect::<IndexSet<_>>().into_iter().collect();
            if !seen.insert(alternatives.clone()) {
                continue;
            }
            for term in alternatives {
                let Some(posting) = self.postings.get(term) else { continue };
                let idf = self.idf_of(posting.len());
                for (slot, freq) in posting {
                    let Some(doc) = &self.docs[*slot] else { continue };
                    if !*accepted[*slot].get_or_insert_with(|| accept(&doc.key)) {
                        continue;
                    }
                    let norm = freq + K1 * (1.0 - B + (B * doc.length) / avg);
                    let score = (idf * freq * (K1 + 1.0)) / norm;
                    if score > best[*slot] {
                        if best[*slot] == 0.0 {
                            held.push(*slot);
                        }
                        best[*slot] = score;
                    }
                }
            }
            for slot in held.drain(..) {
                scores[slot] += std::mem::take(&mut best[slot]);
                hits.insert(slot);
            }
        }
        let mut hits: Vec<Bm25Hit> = hits
            .into_iter()
            .filter_map(|slot| self.docs[slot].as_ref().map(|doc| Bm25Hit { key: doc.key.to_string(), score: scores[slot] }))
            .collect();
        sort::sort_by(&mut hits, |a, b| {
            b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal).then_with(|| str16::compare(&a.key, &b.key))
        });
        hits.truncate(limit);
        hits
    }
}

#[cfg(test)]
#[path = "bm25_test.rs"]
mod bm25_test;
