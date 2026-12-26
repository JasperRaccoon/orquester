//! Port of apps/daemon/src/knowledge/search/similarity.ts
//!
//! Entry-to-entry similarity (retrieval spec docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md):
//!
//! - "Similar entries and possible duplicates (R5)" — [`KnowledgeSimilarity::for_entry`];
//! - "Near-duplicates on save (R6)" — [`KnowledgeSimilarity::similar_for_saved`];
//! - "Similarity graph (R7)" — [`KnowledgeSimilarity::graph`].
//!
//! Crossed with the concept graph (phase 2 spec docs/superpowers/specs/2026-10-27-knowledge-phase2-cross-graph-design.md, "Cross-graph
//! derivations"): distinctive shared concepts, contradictions, cluster concepts and novelty.
//!
//! Vectors are read only through the [`KnowledgeVectorIndex`] port (entry vectors are L2-normalized means, so a dot product is the cosine). Every
//! result is scoped: only entries the caller can see are compared, listed or drawn, and an entry is never similar to itself.
use super::cluster_labels::KnowledgeClusterLabelsPort;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    KnowledgeDisagreement, KnowledgeEntryMeta, KnowledgeEntrySummary, KnowledgeNovelty, KnowledgeSimilarEntry, KnowledgeSimilarityGraphResponse,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairChecksPort, KnowledgeStorePort, KnowledgeVectorIndex};
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptPause;
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::visibility::KnowledgeScope;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::{Rc, Weak};

/// `similar` on an entry (all reasons together).
const KNOWLEDGE_SIMILAR_MAX: usize = 8;
/// `possible_duplicates` on an entry.
const KNOWLEDGE_DUPLICATES_MAX: usize = 3;
/// Same-author entries considered for `similar`.
const SAME_AUTHOR_MAX: usize = 2;
/// Shared concepts named in a `concepts` reason.
const SHARED_CONCEPTS_NAMED: usize = 3;
/// `similar` on a saved entry.
const KNOWLEDGE_SAVE_SIMILAR_MAX: usize = 3;
/// Neighbours per node the spanning forest chooses from (at least `k`).
const TREE_CANDIDATES: usize = 8;
/// Work between two yields to the event loop while drawing the graph (spec: at most every 50 ms).
const YIELD_EVERY_MS: f64 = 40.0;
/// Similarity graphs kept (per scope, k, limit, index generation, graph revision and node set).
const GRAPH_CACHE_SIZE: usize = 8;
/// Latest graphs kept for novelty and saves, one per scope and model (more scopes than the graph cache: they are read without drawing).
const LATEST_SIZE: usize = 32;
/// A scope whose latest graph was drawn in the background this recently is not drawn again in the background (its latest may have been evicted by
/// other scopes) unless the vectors or the concept graph moved since: novelty and saves read `None` meanwhile.
const BACKGROUND_REDRAW_MS: i64 = 5 * 60_000;
/// Background draws remembered for [`BACKGROUND_REDRAW_MS`] (the least recent go first).
const BACKGROUND_DRAWS_MAX: usize = 256;
/// How the graph's clusters and labels are made; part of the cache key, so a daemon never serves a graph drawn by an older rule. Bump it whenever
/// clustering or labelling changes.
const GRAPH_ALGORITHM: &str = "communities-v3";
/// The exponent on a cluster edge's rescaled similarity (`cluster_weight`): squaring widens the gap between a close neighbour and a loose one, which
/// the narrow cone of e5-style models (any two entries at 0.73–0.99) otherwise flattens.
const CLUSTER_WEIGHT_POWER: i32 = 2;
/// Each node's nearest neighbours the clusters are found over (whatever `k` is drawn, so the clusters do not change with it). Few on purpose: with 8,
/// the many loose links between neighbouring topics outweigh the close ones within them and modularity merges the topics (126 real entries: SEO,
/// marketing playbooks and pricing as one cluster of 51); with 4 they separate.
const CLUSTER_NEIGHBOURS: usize = 4;
/// A community of more than max(`CLUSTER_SPLIT_MIN`, `CLUSTER_SPLIT_SHARE` of the drawn entries) is found again over its own links, and split when
/// less than `CLUSTER_SPLIT_MAX_ACROSS` of its link weight runs between the parts found. Surveys (a synthesis, a map or audit note:
/// `is_survey_entry`) are left out of the links and join a cluster after: close to every topic they survey, they glued the topics together. Without
/// them modularity still merges the research notes, which share a style, into one community (126 real entries: teardowns, Instagram, SEO content and
/// landing pages as one of 39 with its surveys): its resolution limit, which a pass over the community alone does not have. Its parts share 35% of its
/// link weight (teardowns 9, SEO content 9, growth 9 and 5 more); the 34 App Store rule notes' parts share 49%, one topic kept whole. A global
/// resolution above 1 split both, and the small groups of a small base too.
const CLUSTER_SPLIT_MIN: usize = 12;
const CLUSTER_SPLIT_SHARE: f64 = 0.2;
const CLUSTER_SPLIT_MAX_ACROSS: f64 = 0.4;
/// Concept types (lower case) that say who wrote or published entries, not what they are about: never a cluster label.
pub const NON_TOPIC_CONCEPT_TYPES: &[&str] = &["person", "organization", "company"];
/// Concept types (lower case) that make a claim (a single-source claim is one nobody else backs; novelty lists them first).
pub const CLAIM_CONCEPT_TYPES: &[&str] = &["tactic", "rule", "guideline", "result", "metric"];
/// A concept is distinctive when it is linked to at most max(`DISTINCTIVE_MIN_ENTRIES`, `DISTINCTIVE_SHARE` of the visible entries) of them (phase 2
/// spec, "Hybrid similarity"): 126 entries → at most 3, 2,000 → at most 60. Two entries sharing one say more than two sharing "SEO".
const DISTINCTIVE_SHARE: f64 = 0.03;
const DISTINCTIVE_MIN_ENTRIES: f64 = 2.0;
/// Similar entries are ordered by meaning plus `DISTINCTIVE_BONUS` of the model's good→strong band per distinctive shared concept, for at most
/// `DISTINCTIVE_BONUS_CONCEPTS` of them. With e5 (good 0.83, strong 0.87) that is +0.01 a concept, +0.03 at most: it reorders entries whose meaning is
/// within 0.03, never lifts one past a neighbour a band closer, and meaning still decides between any two entries further apart.
const DISTINCTIVE_BONUS: f64 = 0.25;
const DISTINCTIVE_BONUS_CONCEPTS: usize = 3;
/// A similar entry by meaning alone, with no concept in common though both are linked, must be about as close as the two entries' own nearest
/// neighbours are to them: 2·cos − r(a) − r(b) ≥ −`UNSHARED_HUB_MARGIN`, r = the mean similarity to an entry's `UNSHARED_HUB_NEIGHBOURS` nearest (the
/// hubness correction link gaps use, `gaps.rs`). A margin of 0: such a pair must reach the two entries' usual closeness on average (126 real entries:
/// daniel's VPN post ~ "How ChatGPT Actually Picks Sources" 0.896, no concept shared, falls below it).
const UNSHARED_HUB_NEIGHBOURS: usize = 10;
const UNSHARED_HUB_MARGIN: f64 = 0.0;
/// Entries listed in `similar` because they contradict this one (even below the meaning bar).
const CONTRADICTIONS_SIMILAR_MAX: usize = 3;
/// Entries listed in an entry's `disagreements` (every one counted in `disagreements_total`).
const DISAGREEMENTS_MAX: usize = 20;
/// Concepts named per cluster (`KnowledgeSimilarityCluster::concepts`).
const CLUSTER_CONCEPTS_MAX: usize = 5;
/// Concepts named in an entry's `novelty`.
const NOVELTY_CONCEPTS_MAX: usize = 8;
/// Entries whose shingles (`shingles`) are kept for the near-copy check.
const SHINGLES_CACHE_SIZE: usize = 256;

/// The most entries a concept can be linked to and still be distinctive, among `visible` entries.
pub fn distinctive_limit(visible: usize) -> f64 {
    DISTINCTIVE_MIN_ENTRIES.max(visible as f64 * DISTINCTIVE_SHARE)
}

/// TS `NonNullable<KnowledgeSaveResult["similar"]>[number]`.
pub use orq_api_5::api_pkg::KnowledgeSaveSimilar as KnowledgeSavedSimilar;
/// A similarity cluster as entries name it (`KnowledgeNovelty::cluster`, `KnowledgeSaveResult::cluster`).
pub use orq_api_5::api_pkg::KnowledgeClusterRef;

/// TS `Pick<KnowledgeStorePort, "listMeta" | "getMeta">`: the entries, as similarity and insights read them. Every [`KnowledgeStorePort`] is one; a
/// store that is not (the tests' fake) implements it itself. A store trait others hold as `Rc<dyn …>` must name it as a supertrait to coerce.
pub trait KnowledgeSimilarityStore {
    /// Every entry's metadata (no bodies), in stored order.
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]>;
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>>;
}
impl<T: KnowledgeStorePort + ?Sized> KnowledgeSimilarityStore for T {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        orq_knowledge_linking_1::knowledge::ports::KnowledgeEntryMirror::list_meta(self)
    }
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>> {
        KnowledgeStorePort::get_meta(self, id)
    }
}

/// Options of [`KnowledgeSimilarity::new`]. Their functions must not hold a strong reference to it.
#[derive(Clone)]
pub struct KnowledgeSimilarityOptions {
    pub store: Rc<dyn KnowledgeSimilarityStore>,
    pub graph: Rc<KnowledgeGraph>,
    /// The vector index, read per call; `None` while there is none.
    pub index: Rc<dyn Fn() -> Option<Rc<dyn KnowledgeVectorIndex>>>,
    /// An entry as the read views show it (snippet, visible collections, link count, citation).
    pub summary: Rc<dyn Fn(&KnowledgeEntryMeta, &KnowledgeScope) -> KnowledgeEntrySummary>,
    /// An entry's body as indexed (the near-copy check of duplicates); `None` when unknown.
    pub body: Rc<dyn Fn(&str) -> Option<Rc<str>>>,
    /// The entries whose text names a phrase (`KnowledgeSearch::entries_naming`), unscoped: a Tool another visible entry names is not new on an
    /// entry's page. `None`: none.
    pub naming: Option<Rc<dyn Fn(&str) -> Vec<String>>>,
    /// Linking's LLM pair checks, read per call; `None` or answering `None`: none.
    pub pair_checks: Option<Rc<dyn Fn() -> Option<Rc<dyn KnowledgePairChecksPort>>>>,
    /// Moves whenever the pair checks change (part of the graph's cache key); `None`: never.
    pub pair_checks_revision: Option<Rc<dyn Fn() -> i64>>,
    /// Milliseconds now (background draws are spaced by it); `rt::time::now_ms` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// What [`KnowledgeSimilarity::for_entry`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeEntrySimilarity {
    pub similar: Vec<KnowledgeSimilarEntry>,
    pub possible_duplicates: Vec<KnowledgeSimilarEntry>,
    pub disagreements: Vec<KnowledgeDisagreement>,
    pub disagreements_total: i64,
}

/// The query of [`KnowledgeSimilarity::graph`]; each clamped to its range, `None`: the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeSimilarityGraphOptions {
    /// Neighbours drawn per entry.
    pub k: Option<i64>,
    /// Most recent embedded entries drawn.
    pub limit: Option<i64>,
}

/// The dot product over the shorter length (the cosine of two entry vectors).
pub fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).fold(0.0, |sum, (x, y)| sum + f64::from(*x) * f64::from(*y))
}

/// To 4 decimals (`Math.round`).
pub fn round(value: f64) -> f64 {
    rt::num::round(value * 1e4) / 1e4
}

/// `saved_at` descending (`localeCompare`), then id.
pub fn newest_first(a: &KnowledgeEntryMeta, b: &KnowledgeEntryMeta) -> Ordering {
    todo!()
}

/// A stable key for what a scope lets through.
pub fn scope_key(scope: &KnowledgeScope) -> String {
    todo!()
}

/// Gives the event loop a turn once `YIELD_EVERY_MS` of work has passed since the last one (or since this call).
pub fn yielder() -> ConceptPause {
    todo!()
}

/// Similar entries, possible duplicates, near-duplicates on save, novelty and the similarity graph (see the module header).
pub struct KnowledgeSimilarity {
    options: KnowledgeSimilarityOptions,
    /// LLM topic names for clusters ([`Self::connect_cluster_labels`]); `None`: the concept labels only.
    cluster_names: RefCell<Option<Rc<dyn KnowledgeClusterLabelsPort>>>,
    /// Background draws and shared graph computations outlive the call that starts them.
    this: Weak<Self>,
}
impl KnowledgeSimilarity {
    pub fn new(options: KnowledgeSimilarityOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { options, cluster_names: RefCell::new(None), this: this.clone() })
    }

    /// Moves whenever an LLM cluster name is added (part of every cache over the graph's labels); `None` when none are connected.
    pub fn cluster_labels_revision(&self) -> Option<i64> {
        let names = self.cluster_names.borrow().clone();
        names.map(|names| names.revision())
    }

    /// Clusters of 3+ entries take the LLM's topic name from `port` when it has one and the caller sees every entry it was named from (else their
    /// concept label, as without it); the unscoped default draw asks it for the ones it lacks (`cluster_labels.rs`). `None` disconnects.
    pub fn connect_cluster_labels(&self, port: Option<Rc<dyn KnowledgeClusterLabelsPort>>) {
        let previous = self.cluster_names.replace(port);
        drop(previous);
    }

    /// The entry's `similar` and `possible_duplicates` (spec R5): the union of its nearest entries by meaning (cosine ≥ `good`, up to 8), the entries
    /// sharing concepts with it, the 2 most recent by the same author or handle, and up to 3 entries that contradict it (`find_contradictions`, always
    /// kept among the 8, even below `good`); one close in meaning alone, sharing no concept though both are linked, only at its two entries' usual
    /// closeness ([`UNSHARED_HUB_MARGIN`]); each with every reason that applies; ordered by similarity plus the distinctive-concept bonus
    /// ([`DISTINCTIVE_BONUS`]; none last), shared concepts, then newest; at most 8. A candidate sharing a visible concept with it has the `concepts`
    /// reason whichever way it was found. Duplicates: up to 3 at cosine ≥ `duplicate` whose text is a near-copy of its own. Only entries `scope` lets
    /// through; never the entry itself.
    ///
    /// `disagreements`: every entry that contradicts it, in the same order (checked first, then the closest), up to [`DISAGREEMENTS_MAX`], whatever the
    /// `similar` cap; `disagreements_total` counts them all. `find_contradictions` is symmetric, so B is on A's list whenever A is on B's.
    pub fn for_entry(&self, id: &str, scope: &KnowledgeScope) -> KnowledgeEntrySimilarity {
        todo!()
    }

    /// What the entry adds: its concepts no other visible entry has, in these words or in others (`backing_concepts`), nor, for a claim, answers the
    /// same question of (`same_question`, or a compound's main step: `answered_elsewhere_test`), nor, for a Tool, names in its text (`naming`); never
    /// one that names the entry's or its cluster's topic; claims first, people and organizations last, up to 8; and the cluster it sits in by the
    /// latest similarity graph drawn for `scope` (any `k` and `limit`: the layer's, insights'). Null cluster when none is drawn yet: it never waits for
    /// one, it starts drawing one in the background for the next read. `None` while the entry has no vectors.
    pub fn novelty(&self, id: &str, scope: &KnowledgeScope) -> Option<KnowledgeNovelty> {
        todo!()
    }

    /// The cluster each of `entry_ids` (entries one save just created) joins, by its nearest drawn neighbours in the latest similarity graph for
    /// `scope` (entries of the same save aside); `None` when it has no vectors yet, no graph was drawn yet (one is then drawn in the background), or its
    /// neighbours are a singleton or none. Never waits: it reads what is already drawn.
    pub fn clusters_for_saved(&self, entry_ids: &[String], scope: &KnowledgeScope) -> IndexMap<String, Option<KnowledgeClusterRef>> {
        todo!()
    }

    /// Resolves once the similarity graphs drawn in the background have been drawn (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }

    /// For each of `entry_ids` (entries one save just created) that has vectors: up to 3 entries `scope` lets through, not among `entry_ids`, at cosine
    /// ≥ the model's `duplicate` threshold whose text is a near-copy of its own, closest first. Entries without vectors (not embedded within the
    /// save's wait) get an empty list.
    pub fn similar_for_saved(&self, entry_ids: &[String], scope: &KnowledgeScope) -> IndexMap<String, Vec<KnowledgeSavedSimilar>> {
        todo!()
    }

    /// The similarity layer (spec R7) over the entries `scope` lets through: the most recent `limit` embedded ones as nodes; each node's top-`k`
    /// neighbours (cosine ≥ `minimum`) as edges, plus a maximum spanning forest over each node's top-max(k, 8) neighbours (`tree: true`); clusters =
    /// modularity communities (`communities`) over each non-survey node's top-4 non-survey neighbours weighted by `cluster_weight`, an oversize one
    /// found again over its own links ([`CLUSTER_SPLIT_MIN`]), each survey then joining the one its top-4 weigh most in; largest first, labelled and
    /// given their concepts by `cluster_labels`. Every edge carries the concepts its two entries share; two drawn entries that contradict each other
    /// (`find_contradictions`) are joined by an edge marked `contradicts` (added, not part of the forest, when they were not neighbours). Cached per
    /// algorithm, scope, k, index generation, graph revision, pair checks and drawn entries (which `limit` decides); yields to the event loop while it
    /// computes. Dropping the future does not stop a computation others share.
    pub async fn graph(&self, query: KnowledgeSimilarityGraphOptions, scope: &KnowledgeScope) -> KnowledgeSimilarityGraphResponse {
        todo!()
    }
}
