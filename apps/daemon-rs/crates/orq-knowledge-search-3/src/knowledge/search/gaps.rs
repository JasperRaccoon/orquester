//! Port of apps/daemon/src/knowledge/search/gaps.ts
//!
//! Link gaps (phase 2 spec, "Link gaps"): pairs of linked entries that are very close in meaning but share no concept, so linking missed what ties
//! them. The re-linker queues both entries; insights lists the pairs. Pure over the ports; yields to the event loop on large sets.
//!
//! Two artefacts are left out (126 real entries: 63 pairs at `strong` before, 15 after):
//!
//! - Concepts are compared by name ([`link_gap_concept_key`]): myKG can extract one thing under two types ("App Store" as a Channel and as a
//!   Platform), and two entries linked to it that way are linked (18 of the 63).
//! - Hubs: a long guide or a survey is close to nearly everything (its mean vector sits in the middle of the base), so a pair counts only when it is
//!   about as close as each entry's own nearest neighbours are to it: 2·cos − r(a) − r(b) ≥ −[`HUB_MARGIN`], r = the mean similarity to an entry's
//!   [`HUB_NEIGHBOURS`] nearest (CSLS, the usual hubness correction). This drops 30 of the remaining 45 (a 20k-character marketing guide, the
//!   contradiction map and the App Store checklists against short posts), and keeps pairs like an iPhone-permissions post and the iOS fingerprinting
//!   note.
use indexmap::IndexSet;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorIndex;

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
    /// Each entry's nearest neighbours considered (5 when `None`).
    pub neighbours: Option<usize>,
    /// Whether two entries are about the same thing beyond their closeness (`a` < `b`; e.g. claims of theirs close in meaning): a pair it refuses is
    /// no gap. `None`: every pair is.
    pub related: Option<&'a dyn Fn(&str, &str) -> bool>,
}

const YIELD_EVERY_MS: f64 = 40.0;
/// Nearest entries whose mean similarity is an entry's usual closeness (`r` of the hubness correction).
const HUB_NEIGHBOURS: usize = 10;
/// How far below its two entries' usual closeness a pair may be and still be a gap.
const HUB_MARGIN: f64 = 0.025;

/// A concept (its name) as link gaps compare it: without case, accents or spacing.
pub fn link_gap_concept_key(concept_name: &str) -> String {
    todo!()
}

/// The link gaps among `ids`, closest first (see the module header).
pub async fn find_link_gaps(options: FindLinkGapsOptions<'_>) -> Vec<KnowledgeLinkGapPair> {
    todo!()
}
