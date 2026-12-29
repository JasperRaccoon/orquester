//! Port of apps/daemon/src/knowledge/search/gaps.ts
//!
//! Link gaps: pairs of linked entries that are very close in meaning but share no concept, so linking missed what ties
//! them. The re-linker queues both entries; insights lists the pairs. Pure over the ports; yields to the event loop on large sets.
//!
//! Two artefacts are left out:
//!
//! - Concepts are compared by name ([`link_gap_concept_key`]): myKG can extract one thing under two types ("App Store" as a Channel and as a
//!   Platform), and two entries linked to it that way are linked.
//! - Hubs: a long guide or a survey is close to nearly everything (its mean vector sits in the middle of the base), so a pair counts only when it is
//!   about as close as each entry's own nearest neighbours are to it: 2·cos − r(a) − r(b) ≥ −[`HUB_MARGIN`], r = the mean similarity to an entry's
//!   [`HUB_NEIGHBOURS`] nearest (CSLS, the usual hubness correction).
use indexmap::{IndexMap, IndexSet};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorIndex;
use orq_knowledge_search_2::knowledge::search::similarity::TopSimilarities;
use rt::{re, sort, str16};
use std::cmp::Ordering;
use std::rc::Rc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeLinkGapPair {
    /// Sorted: `a` < `b`.
    pub a: String,
    pub b: String,
    pub similarity: f64,
}

#[derive(Clone, Copy)]
pub struct FindLinkGapsOptions<'a> {
    /// Candidate entries (already scoped by the caller); only those with vectors and concepts count.
    pub ids: &'a [String],
    pub index: &'a dyn KnowledgeVectorIndex,
    /// The concepts linked to an entry, as [`link_gap_concept_key`]s (empty: not linked yet, never a gap).
    pub concepts_of: &'a dyn Fn(&str) -> IndexSet<String>,
    /// Similarity at or above which a pair must share a concept (the model's `strong` threshold).
    pub minimum: f64,
    /// At most this many pairs, closest first (after `exclude`); `usize::MAX` for all.
    pub limit: usize,
    /// Pairs left out before the limit applies (`a` < `b`): e.g. the ones a caller already handled.
    pub exclude: Option<&'a dyn Fn(&str, &str) -> bool>,
    /// Whether two entries are about the same thing beyond their closeness (`a` < `b`; e.g. claims of theirs close in meaning): a pair it refuses is
    /// no gap. `None`: every pair is.
    pub related: Option<&'a dyn Fn(&str, &str) -> bool>,
}

const YIELD_EVERY_MS: f64 = 40.0;
/// Each entry's nearest neighbours considered.
const NEIGHBOURS: usize = 5;
/// Nearest entries whose mean similarity is an entry's usual closeness (`r` of the hubness correction).
const HUB_NEIGHBOURS: usize = 10;
/// How far below its two entries' usual closeness a pair may be and still be a gap.
const HUB_MARGIN: f64 = 0.025;

/// A concept (its name) as link gaps compare it: without case, accents or spacing.
pub fn link_gap_concept_key(concept_name: &str) -> String {
    let bare = re!(r"\p{M}+", "gu").replace(&str16::nfkd(concept_name), "").to_lowercase();
    str16::trim(&re!(r"\s+", "g").replace(&bare, " ")).to_owned()
}

/// A candidate entry.
struct Row<'a> {
    id: &'a str,
    vector: Rc<[f32]>,
    concepts: IndexSet<String>,
}

/// Highest first.
fn closest(x: f64, y: f64) -> Ordering {
    y.partial_cmp(&x).unwrap_or(Ordering::Equal)
}

/// Gives the event loop a turn once [`YIELD_EVERY_MS`] of work has passed since the last one.
async fn pause(since: &mut f64) {
    if rt::time::monotonic_ms() - *since < YIELD_EVERY_MS {
        return;
    }
    rt::promise::tick().await;
    *since = rt::time::monotonic_ms();
}

/// The link gaps among `ids`, closest first (see the module header).
pub async fn find_link_gaps(options: FindLinkGapsOptions<'_>) -> Vec<KnowledgeLinkGapPair> {
    let mut rows: Vec<Row<'_>> = Vec::new();
    for id in options.ids {
        let vector = options.index.entry_vector(id);
        let concepts = (options.concepts_of)(id);
        if let Some(vector) = vector
            && !concepts.is_empty()
        {
            rows.push(Row { id, vector, concepts });
        }
    }
    let mut pairs: IndexMap<(String, String), f64> = IndexMap::new();
    let mut since = rt::time::monotonic_ms();
    // Each row's nearest neighbours at or above `minimum`, and its usual closeness.
    let mut near: Vec<Vec<(usize, f64)>> = Vec::with_capacity(rows.len());
    let mut usual: Vec<f64> = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        let mut best: Vec<(usize, f64)> = Vec::new();
        let mut top = TopSimilarities::new(HUB_NEIGHBOURS);
        for (j, other) in rows.iter().enumerate() {
            if j == i {
                continue;
            }
            let mut dot = 0.0;
            for (x, y) in row.vector.iter().zip(other.vector.iter()) {
                dot += f64::from(*x) * f64::from(*y);
            }
            top.offer(dot);
            if dot >= options.minimum {
                best.push((j, dot));
            }
        }
        sort::sort_by(&mut best, |x, y| closest(x.1, y.1).then_with(|| x.0.cmp(&y.0)));
        best.truncate(NEIGHBOURS);
        near.push(best);
        usual.push(top.mean());
        pause(&mut since).await;
    }
    for (i, row) in rows.iter().enumerate() {
        for (j, similarity) in &near[i] {
            let other = &rows[*j];
            if 2.0 * similarity - usual[i] - usual[*j] < -HUB_MARGIN {
                continue;
            }
            if other.concepts.iter().any(|concept| row.concepts.contains(concept)) {
                continue;
            }
            let (a, b) = if str16::compare(row.id, other.id) == Ordering::Less { (row.id, other.id) } else { (other.id, row.id) };
            let key = (a.to_owned(), b.to_owned());
            if pairs.contains_key(&key) || options.exclude.is_some_and(|exclude| exclude(a, b)) || options.related.is_some_and(|related| !related(a, b)) {
                continue;
            }
            pairs.insert(key, *similarity);
        }
        pause(&mut since).await;
    }
    let mut found: Vec<KnowledgeLinkGapPair> = pairs.into_iter().map(|((a, b), similarity)| KnowledgeLinkGapPair { a, b, similarity }).collect();
    sort::sort_by(&mut found, |x, y| {
        closest(x.similarity, y.similarity).then_with(|| str16::compare(&x.a, &y.a)).then_with(|| str16::compare(&x.b, &y.b))
    });
    found.truncate(options.limit);
    found
}

#[cfg(test)]
#[path = "gaps_test.rs"]
mod gaps_test;
