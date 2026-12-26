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
use super::communities::{WeightedEdge, communities};
use super::near_copy::{NEAR_COPY_MIN_RESEMBLANCE, resemblance, shingles};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_K, KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_NODES, KNOWLEDGE_SIMILARITY_GRAPH_MAX_K,
    KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES, KnowledgeConceptRef, KnowledgeContradictionSource, KnowledgeDisagreement, KnowledgeEntryMeta,
    KnowledgeEntrySummary, KnowledgeNovelty, KnowledgeRelatedReason, KnowledgeSimilarEntry, KnowledgeSimilarityCluster, KnowledgeSimilarityEdge,
    KnowledgeSimilarityGraphResponse, KnowledgeSimilarityGraphTotals, KnowledgeSimilarityNode, knowledge_citation,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairChecksPort, KnowledgeStorePort, KnowledgeVectorIndex, KnowledgeVectorThresholds};
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptPause;
use orq_knowledge_search_1::knowledge::search::contradictions::{
    FindContradictionsOptions, KnowledgeContradictionFound, find_contradictions, is_survey_entry,
};
use orq_knowledge_search_1::knowledge::search::filters::normalize_author;
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::same_question::{AnsweredElsewhereTest, SameQuestion, answered_elsewhere_test, concepts_by_type, names_topic};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, entry_in_scope, visible_collections};
use orq_knowledge_transfer_1::knowledge::search::text::tokenize;
use rt::json::non_empty;
use rt::{Promise, crypto, intl, json, re, sort, str16, time};
use serde_json::json;
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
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

/// A candidate edge's weight for clustering: its similarity rescaled from [minimum, 1] to [0, 1], squared. Below the model's `minimum` two entries are
/// unrelated, so the scale starts there rather than at 0 — with e5's 0.78 floor a 0.83 (`good`) neighbour weighs 0.05, a 0.90 one 0.30 and a 0.95 one
/// 0.59, where raw cosines would weigh them 0.83, 0.90 and 0.95, nearly alike.
fn cluster_weight(similarity: f64, minimum: f64) -> f64 {
    let scaled = (similarity - minimum) / (1.0 - minimum);
    if scaled > 0.0 { scaled.powi(CLUSTER_WEIGHT_POWER) } else { 0.0 }
}

/// `text` on one-space gaps, trimmed.
fn one_line(text: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// A label compared without case or spacing ("App Store" as a Channel and as a Platform are one).
fn label_key(name: &str) -> String {
    one_line(&str16::nfc(name).to_lowercase())
}

fn has_type(types: &[&str], concept_type: &str) -> bool {
    types.contains(&concept_type.to_lowercase().as_str())
}

/// The larger number first; a NaN, or two equal infinities, tie.
fn larger(a: f64, b: f64) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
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

/// The concepts a candidate shares with the entry.
struct SharedConcepts {
    /// Named: up to [`SHARED_CONCEPTS_NAMED`], the distinctive ones first.
    refs: Vec<KnowledgeConceptRef>,
    shared: usize,
    distinctive: Vec<KnowledgeConceptRef>,
}

struct Candidate {
    meta: Rc<KnowledgeEntryMeta>,
    similarity: Option<f64>,
    concepts: Option<SharedConcepts>,
    author: Option<String>,
    contradiction: Option<KnowledgeContradictionFound>,
}
impl Candidate {
    fn new(meta: Rc<KnowledgeEntryMeta>) -> Self {
        Self { meta, similarity: None, concepts: None, author: None, contradiction: None }
    }
}

/// The candidate for an entry, made when there is none yet.
fn candidate(candidates: &mut IndexMap<String, Candidate>, other: Rc<KnowledgeEntryMeta>) -> &mut Candidate {
    candidates.entry(other.id.clone()).or_insert_with(|| Candidate::new(other))
}

/// An entry and how close it is.
struct Neighbour {
    meta: Rc<KnowledgeEntryMeta>,
    similarity: f64,
}
fn closest_first(a: &Neighbour, b: &Neighbour) -> Ordering {
    larger(a.similarity, b.similarity).then_with(|| newest_first(&a.meta, &b.meta))
}

/// The drawn entries' title tokens (one map per entry: token → the word it came from, lowercased) and in how many titles each token occurs.
struct TitleStats {
    tokens: Vec<IndexMap<String, String>>,
    df: HashMap<String, usize>,
}
impl TitleStats {
    fn new(drawn: &[Rc<KnowledgeEntryMeta>]) -> Self {
        let tokens: Vec<_> = drawn.iter().map(|meta| title_tokens(&meta.title)).collect();
        let mut df = HashMap::new();
        for token in tokens.iter().flat_map(IndexMap::keys) {
            *df.entry(token.clone()).or_insert(0) += 1;
        }
        Self { tokens, df }
    }
}

/// A title's tokens (`tokenize`), each with the lowercased word it was made from ("ads" for "ad").
fn title_tokens(title: &str) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    for word in re!(r"[\p{L}\p{N}]+", "gu").match_strs(&str16::nfc(title)) {
        if let Some(token) = tokenize(word).into_iter().next() {
            out.entry(token).or_insert_with(|| word.to_lowercase());
        }
    }
    out
}

/// What the similarity graph caches: everything but the per-request node fields.
struct GraphStructure {
    /// Drawn entries, most recent first (index = position in every array below).
    ids: Vec<String>,
    /// Entry id → its index in `ids`.
    position: HashMap<String, usize>,
    cluster: Vec<usize>,
    degree: Vec<i64>,
    edges: Vec<KnowledgeSimilarityEdge>,
    clusters: Vec<KnowledgeSimilarityCluster>,
    /// Per cluster: the entries an LLM label was named from (`clusters[i].label` is that label), or `None` for a concept label. Checked again whenever
    /// the graph is served: a label never outlives its visibility ([`KnowledgeSimilarity::cluster_label`]).
    label_sources: Vec<Option<Rc<[String]>>>,
    /// Per cluster: the concept label, shown instead of an LLM label one of whose sources is hidden.
    concept_labels: Vec<Option<String>>,
    /// Clusters drawn without an LLM label (member ids, most central first): asked for by the default unscoped draw.
    unnamed: Vec<Vec<String>>,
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

/// The best `size` similarities offered, and their mean (an entry's usual closeness: the `r` of CSLS).
struct TopSimilarities {
    best: Vec<f64>,
    size: usize,
}
impl TopSimilarities {
    fn new(size: usize) -> Self {
        Self { best: Vec::with_capacity(size), size }
    }
    fn offer(&mut self, similarity: f64) {
        if self.best.len() == self.size {
            if self.best.last().is_none_or(|last| similarity <= *last) {
                return;
            }
            self.best.pop();
        }
        let mut at = self.best.len();
        while at > 0 && self.best[at - 1] < similarity {
            at -= 1;
        }
        self.best.insert(at, similarity);
    }
    fn mean(&self) -> f64 {
        if self.best.is_empty() { 0.0 } else { self.best.iter().fold(0.0, |sum, value| sum + value) / self.best.len() as f64 }
    }
}

/// An entry's vector, among those compared.
struct Scanned {
    id: String,
    vector: Rc<[f32]>,
}
/// An entry whose usual closeness is asked for, and how close it is to the one it is compared with.
struct ClosenessTarget {
    id: String,
    vector: Option<Rc<[f32]>>,
    to_owner: f64,
}

/// Each target's usual closeness ([`UNSHARED_HUB_NEIGHBOURS`] nearest among `scanned`, itself aside, and the entry they are compared with at
/// `to_owner`), in one pass over `scanned`; 0 for a target without a vector.
fn usual_closeness(targets: &[ClosenessTarget], scanned: &[Scanned]) -> Vec<f64> {
    if targets.is_empty() {
        return vec![];
    }
    let mut tops: Vec<TopSimilarities> = targets
        .iter()
        .map(|target| {
            let mut top = TopSimilarities::new(UNSHARED_HUB_NEIGHBOURS);
            top.offer(target.to_owner);
            top
        })
        .collect();
    for Scanned { id, vector } in scanned {
        for (target, top) in targets.iter().zip(&mut tops) {
            if let Some(own) = &target.vector
                && target.id != *id
            {
                top.offer(dot(own, vector));
            }
        }
    }
    targets.iter().zip(&tops).map(|(target, top)| if target.vector.is_some() { top.mean() } else { 0.0 }).collect()
}

fn clamp(value: Option<i64>, fallback: usize, min: usize, max: usize) -> usize {
    value.map_or(fallback, |value| usize::try_from(value).unwrap_or(0).clamp(min, max))
}

/// `saved_at` descending (`localeCompare`), then id.
pub fn newest_first(a: &KnowledgeEntryMeta, b: &KnowledgeEntryMeta) -> Ordering {
    intl::locale_compare(&b.saved_at, &a.saved_at).then_with(|| str16::compare(&a.id, &b.id))
}

/// A stable key for what a scope lets through.
pub fn scope_key(scope: &KnowledgeScope) -> String {
    let sorted = |set: &IndexSet<String>| {
        let mut ids: Vec<&String> = set.iter().collect();
        sort::sort(&mut ids);
        json!(ids)
    };
    let optional = |set: &Option<Rc<IndexSet<String>>>| set.as_ref().map(|set| sorted(set));
    json::stringify(&json!([optional(&scope.can_see), optional(&scope.filter), scope.unfiled, sorted(&scope.known)]))
}

/// Whether a scope lets every entry through: `All` visibility, no narrowing.
fn unscoped(scope: &KnowledgeScope) -> bool {
    scope.can_see.is_none() && scope.filter.is_none() && scope.unfiled
}

struct UnionFind {
    parent: Vec<usize>,
    size: Vec<usize>,
}
impl UnionFind {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect(), size: vec![1; n] }
    }
    fn find(&mut self, mut x: usize) -> usize {
        let mut root = x;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        while self.parent[x] != root {
            x = std::mem::replace(&mut self.parent[x], root);
        }
        root
    }
    /// Joins the two sets; false when they already were one.
    fn union(&mut self, a: usize, b: usize) -> bool {
        let (mut ra, mut rb) = (self.find(a), self.find(b));
        if ra == rb {
            return false;
        }
        if self.size[ra] < self.size[rb] {
            (ra, rb) = (rb, ra);
        }
        self.parent[rb] = ra;
        self.size[ra] += self.size[rb];
        true
    }
}

/// Gives the event loop a turn once `YIELD_EVERY_MS` of work has passed since the last one (or since this call).
pub fn yielder() -> ConceptPause {
    let since = Rc::new(Cell::new(time::monotonic_ms()));
    Rc::new(move || {
        let since = since.clone();
        Box::pin(async move {
            if time::monotonic_ms() - since.get() < YIELD_EVERY_MS {
                return;
            }
            rt::promise::tick().await;
            since.set(time::monotonic_ms());
        })
    })
}

/// The index with its model's thresholds.
struct Vectors {
    index: Rc<dyn KnowledgeVectorIndex>,
    thresholds: KnowledgeVectorThresholds,
}

/// A text's shingles and the hash of the body they were made from.
struct CachedShingles {
    hash: String,
    shingles: Rc<IndexSet<String>>,
}
/// A graph drawn, or being drawn; `seq` orders the draws.
struct CachedGraph {
    seq: u64,
    structure: Promise<Rc<GraphStructure>>,
}
struct LatestGraph {
    seq: u64,
    structure: Rc<GraphStructure>,
}
/// When a graph was last drawn in the background, and at which vectors and concept graph.
struct BackgroundDraw {
    at: i64,
    generation: i64,
    revision: i64,
}

/// Sets `key` as the most recently used and drops the least recent past `size`.
fn remember_last<T>(map: &mut IndexMap<String, T>, key: String, value: T, size: usize) {
    map.shift_remove(&key);
    map.insert(key, value);
    while map.len() > size {
        map.shift_remove_index(0);
    }
}

/// Similar entries, possible duplicates, near-duplicates on save, novelty and the similarity graph (see the module header).
pub struct KnowledgeSimilarity {
    options: KnowledgeSimilarityOptions,
    /// LLM topic names for clusters ([`Self::connect_cluster_labels`]); `None`: the concept labels only.
    cluster_names: Rc<RefCell<Option<Rc<dyn KnowledgeClusterLabelsPort>>>>,
    /// Entry id → its shingles; least recently used first.
    shingle_cache: RefCell<IndexMap<String, CachedShingles>>,
    /// Similarity graphs drawn in the background (novelty, a save's cluster), by scope and model.
    drawing: RefCell<IndexMap<String, Promise<()>>>,
    /// Insertion order is least recently used first.
    graph_cache: RefCell<IndexMap<String, CachedGraph>>,
    /// The latest graph drawn per scope and model, whatever changed since (novelty and the save's `cluster` read it without waiting for a new one);
    /// least recently used first.
    latest: RefCell<IndexMap<String, LatestGraph>>,
    /// Background draws by scope and model; least recent first.
    background_draws: RefCell<IndexMap<String, BackgroundDraw>>,
    seq: Cell<u64>,
    /// Background draws and shared graph computations outlive the call that starts them.
    this: Weak<Self>,
}
impl KnowledgeSimilarity {
    pub fn new(options: KnowledgeSimilarityOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            options,
            cluster_names: Rc::default(),
            shingle_cache: RefCell::default(),
            drawing: RefCell::default(),
            graph_cache: RefCell::default(),
            latest: RefCell::default(),
            background_draws: RefCell::default(),
            seq: Cell::new(0),
            this: this.clone(),
        })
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

    /// The index with its model's thresholds, or `None` while embeddings are unavailable.
    fn vectors(&self) -> Option<Vectors> {
        let index = (self.options.index)()?;
        let thresholds = index.thresholds()?;
        Some(Vectors { index, thresholds })
    }

    fn visible_meta(&self, id: &str, scope: &KnowledgeScope) -> Option<Rc<KnowledgeEntryMeta>> {
        self.options.store.get_meta(id).filter(|meta| entry_in_scope(meta, scope))
    }

    // R5: similar entries and possible duplicates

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
        let store = &self.options.store;
        let graph = &self.options.graph;
        let Some(meta) = store.get_meta(id) else {
            return KnowledgeEntrySimilarity::default();
        };
        let vectors = self.vectors();
        // The vectors to compare with, and this entry's own.
        let compared = vectors.as_ref().and_then(|vectors| Some((vectors, vectors.index.entry_vector(id)?)));
        let mut candidates: IndexMap<String, Candidate> = IndexMap::new();

        // (a) Nearest by meaning.
        let mut neighbours: Vec<Neighbour> = Vec::new();
        // Every other visible entry's vector (read again for the usual closeness of candidates sharing no concept).
        let mut scanned: Vec<Scanned> = Vec::new();
        let mut own_top = TopSimilarities::new(UNSHARED_HUB_NEIGHBOURS);
        if let Some((vectors, own)) = &compared {
            for other in vectors.index.embedded_ids().iter() {
                if other == id {
                    continue;
                }
                let Some(other_meta) = self.visible_meta(other, scope) else {
                    continue;
                };
                let Some(vector) = vectors.index.entry_vector(other) else {
                    continue;
                };
                let similarity = dot(own, &vector);
                scanned.push(Scanned { id: other.clone(), vector });
                own_top.offer(similarity);
                if similarity >= vectors.thresholds.good {
                    neighbours.push(Neighbour { meta: other_meta, similarity });
                }
            }
            sort::sort_by(&mut neighbours, closest_first);
            for neighbour in neighbours.iter().take(KNOWLEDGE_SIMILAR_MAX) {
                candidate(&mut candidates, neighbour.meta.clone()).similarity = Some(neighbour.similarity);
            }
        }

        // (b) Shared concepts, and the distinctive ones among them.
        let own_concepts = graph.concepts_of_entry(id, scope);
        let related = graph.related_entries(id, scope, KNOWLEDGE_SIMILAR_MAX);
        let distinctive: Box<dyn Fn(&str) -> bool> = if own_concepts.is_empty() { Box::new(|_| false) } else { Box::new(self.distinctive_test(scope)) };
        for other in related {
            if other.id == id {
                continue;
            }
            if let Some(other_meta) = self.visible_meta(&other.id, scope) {
                candidate(&mut candidates, other_meta);
            }
        }

        // (c) The same author or handle, most recent first.
        let normalized = |name: &Option<String>| non_empty(name.as_deref()).map(normalize_author).filter(|name| !name.is_empty());
        let handle = normalized(&meta.handle);
        let author = normalized(&meta.author);
        if handle.is_some() || author.is_some() {
            // Whether both have the name and it is the same one.
            let same_name = |own: &Option<String>, other: &Option<String>| own.is_some() && *own == normalized(other);
            let mut same: Vec<(Rc<KnowledgeEntryMeta>, String)> = Vec::new();
            for other in store.list_meta().iter() {
                if other.id == id || !entry_in_scope(other, scope) {
                    continue;
                }
                if same_name(&handle, &other.handle) {
                    let value = re!(r"^@+").replace(str16::trim(other.handle.as_deref().unwrap_or_default()), "");
                    same.push((other.clone(), value));
                } else if same_name(&author, &other.author) {
                    same.push((other.clone(), one_line(other.author.as_deref().unwrap_or_default())));
                }
            }
            sort::sort_by(&mut same, |a, b| newest_first(&a.0, &b.0));
            for (other_meta, value) in same.into_iter().take(SAME_AUTHOR_MAX) {
                candidate(&mut candidates, other_meta).author = Some(value);
            }
        }

        // (d) Entries that contradict it: checked ones first, then the closest.
        struct Disagreeing {
            found: KnowledgeContradictionFound,
            meta: Rc<KnowledgeEntryMeta>,
            similarity: f64,
        }
        let pair_checks = self.pair_checks();
        let contradicting = find_contradictions(FindContradictionsOptions {
            graph: graph.as_ref(),
            scope,
            pair_checks: pair_checks.as_deref(),
            accept: &|other| if other == id { entry_in_scope(&meta, scope) } else { self.visible_meta(other, scope).is_some() },
            entry_id: Some(id),
            entry_meta: Some(&|other| store.get_meta(other)),
        });
        let mut disagreeing: Vec<Disagreeing> = contradicting
            .into_values()
            .filter_map(|found| {
                let meta = store.get_meta(if found.a == id { &found.b } else { &found.a })?;
                let similarity = compared.as_ref().and_then(|(vectors, own)| cosine(&*vectors.index, own, &meta.id)).unwrap_or(f64::NEG_INFINITY);
                Some(Disagreeing { found, meta, similarity })
            })
            .collect();
        let checked = |item: &Disagreeing| item.found.source == KnowledgeContradictionSource::Checked;
        sort::sort_by(&mut disagreeing, |x, y| {
            checked(y).cmp(&checked(x)).then_with(|| larger(x.similarity, y.similarity)).then_with(|| newest_first(&x.meta, &y.meta))
        });
        for item in disagreeing.iter().take(CONTRADICTIONS_SIMILAR_MAX) {
            candidate(&mut candidates, item.meta.clone()).contradiction = Some(item.found.clone());
        }

        // The concepts every candidate shares with it, however it was found (the distinctive ones named first).
        if !own_concepts.is_empty() {
            for found in candidates.values_mut() {
                let theirs: HashSet<String> = graph.concepts_of_entry(&found.meta.id, scope).into_iter().map(|c| c.id).collect();
                let (telling, rest): (Vec<_>, Vec<_>) =
                    own_concepts.iter().filter(|c| theirs.contains(&c.id)).cloned().partition(|c: &KnowledgeConceptRef| distinctive(&c.id));
                let shared = telling.len() + rest.len();
                if shared == 0 {
                    continue;
                }
                let refs = telling.iter().chain(&rest).take(SHARED_CONCEPTS_NAMED).cloned().collect();
                found.concepts = Some(SharedConcepts { refs, shared, distinctive: telling });
            }
        }

        // Close in meaning alone, sharing no concept although both are linked: listed only when as close as the two entries' own nearest neighbours
        // are to them (hubness, as link gaps read it), so a long article near everything is no similar entry. A possible duplicate is kept whatever
        // its concepts.
        if let Some((vectors, _)) = compared.as_ref().filter(|_| !own_concepts.is_empty()) {
            let tested: Vec<ClosenessTarget> = candidates
                .values()
                .filter(|found| found.concepts.is_none() && found.contradiction.is_none() && found.author.is_none())
                .filter_map(|found| {
                    let to_owner = found.similarity.filter(|similarity| *similarity < vectors.thresholds.duplicate)?;
                    (!graph.concept_ids_of_entry(&found.meta.id).is_empty()).then(|| ClosenessTarget {
                        id: found.meta.id.clone(),
                        vector: vectors.index.entry_vector(&found.meta.id),
                        to_owner,
                    })
                })
                .collect();
            let usual = usual_closeness(&tested, &scanned);
            for (target, usual) in tested.iter().zip(usual) {
                if 2.0 * target.to_owner - own_top.mean() - usual < -UNSHARED_HUB_MARGIN {
                    candidates.shift_remove(&target.id);
                }
            }
        }

        // Every candidate's similarity, when both have vectors (it orders them even below `good`).
        if let Some((vectors, own)) = &compared {
            let known: HashMap<&str, f64> = neighbours.iter().map(|n| (n.meta.id.as_str(), n.similarity)).collect();
            for found in candidates.values_mut() {
                if found.similarity.is_none() {
                    found.similarity = known.get(found.meta.id.as_str()).copied().or_else(|| cosine(&*vectors.index, own, &found.meta.id));
                }
            }
        }

        let to_wire = |found: &Candidate| -> KnowledgeSimilarEntry {
            let mut reasons = Vec::new();
            if let Some(KnowledgeContradictionFound { source, pairs, note, .. }) = &found.contradiction {
                reasons.push(KnowledgeRelatedReason::Contradicts { source: *source, pairs: pairs.clone(), note: note.clone() });
            }
            if let (Some(vectors), Some(similarity)) = (&vectors, found.similarity)
                && similarity >= vectors.thresholds.good
            {
                reasons.push(KnowledgeRelatedReason::Meaning { similarity: round(similarity) });
            }
            if let Some(SharedConcepts { refs, shared, distinctive }) = &found.concepts {
                reasons.push(KnowledgeRelatedReason::Concepts {
                    concepts: refs.clone(),
                    shared: *shared as i64,
                    distinctive: (!distinctive.is_empty()).then(|| distinctive.iter().take(SHARED_CONCEPTS_NAMED).cloned().collect()),
                });
            }
            if let Some(value) = &found.author {
                reasons.push(KnowledgeRelatedReason::Author { value: value.clone() });
            }
            KnowledgeSimilarEntry { entry: (self.options.summary)(&found.meta, scope), similarity: found.similarity.map(round), reasons }
        };

        // Meaning first; each distinctive shared concept adds a bonus too small to outweigh it.
        let bonus = vectors.as_ref().map_or(0.0, |vectors| DISTINCTIVE_BONUS * (vectors.thresholds.strong - vectors.thresholds.good).max(0.0));
        let rank = |found: &Candidate| -> f64 {
            let telling = found.concepts.as_ref().map_or(0, |concepts| concepts.distinctive.len()).min(DISTINCTIVE_BONUS_CONCEPTS);
            found.similarity.map_or(f64::NEG_INFINITY, |similarity| similarity + bonus * telling as f64)
        };
        let shared = |found: &Candidate| found.concepts.as_ref().map_or(0, |concepts| concepts.shared);
        let mut ordered: Vec<&Candidate> = candidates.values().collect();
        sort::sort_by(&mut ordered, |a, b| {
            larger(rank(a), rank(b)).then_with(|| shared(b).cmp(&shared(a))).then_with(|| newest_first(&a.meta, &b.meta))
        });
        // Contradicting entries keep their place among the 8; the rest fill it in order.
        let mut room = KNOWLEDGE_SIMILAR_MAX - ordered.iter().filter(|found| found.contradiction.is_some()).count();
        let similar = ordered
            .into_iter()
            .filter(|found| {
                found.contradiction.is_some() || {
                    let fits = room > 0;
                    room = room.saturating_sub(1);
                    fits
                }
            })
            .map(&to_wire)
            .collect();
        let duplicate = vectors.as_ref().map_or(f64::INFINITY, |vectors| vectors.thresholds.duplicate);
        KnowledgeEntrySimilarity {
            similar,
            possible_duplicates: neighbours
                .iter()
                .filter(|n| n.similarity >= duplicate && self.near_copy(id, &n.meta.id))
                .take(KNOWLEDGE_DUPLICATES_MAX)
                .map(|n| match candidates.get(&n.meta.id) {
                    Some(found) => to_wire(found),
                    // Past the 8 nearest and no candidate otherwise (TS throws a TypeError there): shown for its meaning.
                    None => to_wire(&Candidate { similarity: Some(n.similarity), ..Candidate::new(n.meta.clone()) }),
                })
                .collect(),
            disagreements_total: disagreeing.len() as i64,
            disagreements: disagreeing
                .into_iter()
                .take(DISAGREEMENTS_MAX)
                .map(|Disagreeing { found, meta, similarity }| KnowledgeDisagreement {
                    entry: (self.options.summary)(&meta, scope),
                    similarity: similarity.is_finite().then(|| round(similarity)),
                    source: found.source,
                    pairs: found.pairs,
                    note: found.note,
                })
                .collect(),
        }
    }

    fn pair_checks(&self) -> Option<Rc<dyn KnowledgePairChecksPort>> {
        self.options.pair_checks.as_ref().and_then(|read| read())
    }

    /// Whether two entries' texts are near-copies ([`NEAR_COPY_MIN_RESEMBLANCE`]); never when either body is unknown.
    fn near_copy(&self, a: &str, b: &str) -> bool {
        let (Some(x), Some(y)) = (self.shingles_of(a), self.shingles_of(b)) else {
            return false;
        };
        resemblance(&x, &y) >= NEAR_COPY_MIN_RESEMBLANCE
    }

    fn shingles_of(&self, id: &str) -> Option<Rc<IndexSet<String>>> {
        // Keyed by the body actually read, not the entry's content hash: the two can disagree for a moment (an edit lands in one before the other), and
        // shingles must match the text compared.
        self.options.store.get_meta(id)?;
        let body = (self.options.body)(id)?;
        let hash = crypto::sha1().update(body.as_bytes()).digest_base64();
        let mut cache = self.shingle_cache.borrow_mut();
        let made = match cache.get(id) {
            Some(cached) if cached.hash == hash => cached.shingles.clone(),
            _ => Rc::new(shingles(&body)),
        };
        remember_last(&mut cache, id.to_owned(), CachedShingles { hash, shingles: made.clone() }, SHINGLES_CACHE_SIZE);
        Some(made)
    }

    /// Whether a concept is distinctive among the entries `scope` lets through ([`distinctive_limit`]); memoized per call.
    fn distinctive_test<'a>(&'a self, scope: &'a KnowledgeScope) -> impl Fn(&str) -> bool + 'a {
        let visible = self.options.store.list_meta().iter().filter(|meta| entry_in_scope(meta, scope)).count();
        let limit = distinctive_limit(visible);
        let counts: RefCell<HashMap<String, usize>> = RefCell::default();
        move |concept_id| {
            let known = counts.borrow().get(concept_id).copied();
            let count = known.unwrap_or_else(|| {
                let count = self.options.graph.visible_entries_of(concept_id, scope).len();
                counts.borrow_mut().insert(concept_id.to_owned(), count);
                count
            });
            count as f64 <= limit
        }
    }

    // Novelty (phase 2 spec, "Novelty")

    /// What the entry adds: its concepts no other visible entry has, in these words or in others (`backing_concepts`), nor, for a claim, answers the
    /// same question of (`same_question`, or a compound's main step: `answered_elsewhere_test`), nor, for a Tool, names in its text (`naming`); never
    /// one that names the entry's or its cluster's topic; claims first, people and organizations last, up to 8; and the cluster it sits in by the
    /// latest similarity graph drawn for `scope` (any `k` and `limit`: the layer's, insights'). Null cluster when none is drawn yet: it never waits for
    /// one, it starts drawing one in the background for the next read. `None` while the entry has no vectors.
    pub fn novelty(&self, id: &str, scope: &KnowledgeScope) -> Option<KnowledgeNovelty> {
        let vectors = self.vectors()?;
        let own = vectors.index.entry_vector(id)?;
        let graph = &self.options.graph;
        let structure = self.latest_structure(scope, &*vectors.index);
        if structure.is_none() {
            self.draw_in_background(scope, &*vectors.index);
        }
        let drawn = structure.as_deref().and_then(|structure| {
            let cluster = cluster_of(structure, id, &own, &*vectors.index, vectors.thresholds.minimum, &HashSet::new())?;
            Some((structure, cluster, self.cluster_ref(structure, Some(cluster), scope)?))
        });
        let topics = self.topics_of(id, scope, drawn.as_ref().map(|(structure, cluster, named)| (*structure, *cluster, named.label.as_deref())));
        let rank_of = |concept: &KnowledgeConceptRef| {
            if has_type(CLAIM_CONCEPT_TYPES, &concept.r#type) {
                0
            } else if has_type(NON_TOPIC_CONCEPT_TYPES, &concept.r#type) {
                2
            } else {
                1
            }
        };
        let only_here = |concept_id: &str| graph.visible_entries_of(concept_id, scope).iter().all(|other| other == id);
        let answered_test: OnceCell<AnsweredElsewhereTest> = OnceCell::new();
        let answered = |concept: &KnowledgeConceptRef| {
            let test = answered_test.get_or_init(|| {
                let metas = self.options.store.list_meta();
                let others = metas.iter().filter(|meta| meta.id != id && entry_in_scope(meta, scope)).map(|meta| &meta.id);
                let same_question = graph.answers_same_questions().then(|| -> SameQuestion {
                    let graph = graph.clone();
                    Rc::new(move |a, b| graph.same_question(a, b))
                });
                answered_elsewhere_test(
                    concepts_by_type(others, |entry_id| graph.concepts_of_entry(entry_id, scope), None),
                    same_question,
                    graph.common_concept_words(),
                )
            });
            test(concept, None)
        };
        let mut concepts: Vec<KnowledgeConceptRef> = graph.concepts_of_entry(id, scope).into_iter().filter(|concept| only_here(&concept.id)).collect();
        concepts.sort_by_key(rank_of);
        let mut new_concepts = Vec::new();
        for concept in concepts {
            if new_concepts.len() >= NOVELTY_CONCEPTS_MAX {
                break;
            }
            // Nor said in other words by another entry (a concept that backs it); asked in rank order, only as far as listed.
            if !graph.backing_concepts(&concept.id).iter().all(|backing| only_here(backing)) {
                continue;
            }
            // What the entry or its cluster is about is no claim it adds.
            if topics.iter().any(|topic| names_topic(&concept.name, topic)) {
                continue;
            }
            // Another entry answers the same question ("Warm up by swiping 15-30 min" / "TikTok account warm-up").
            if has_type(CLAIM_CONCEPT_TYPES, &concept.r#type) && answered(&concept) {
                continue;
            }
            // A tool another visible entry names in its text ("Find My iPhone" in jason's step 4) is not new here.
            if concept.r#type.to_lowercase() == "tool"
                && let Some(naming) = &self.options.naming
                && naming(&concept.name).iter().any(|other| other != id && self.visible_meta(other, scope).is_some())
            {
                continue;
            }
            new_concepts.push(concept);
        }
        let cluster = drawn.map(|(_, _, named)| named);
        Some(KnowledgeNovelty { new_concepts, cluster })
    }

    /// What an entry is about as a whole, for its novelty: its title and, in a drawn cluster (its index and label), the cluster's label and the names
    /// of the concepts (not who wrote them: a person, an organization) linked to most of its entries.
    fn topics_of(&self, id: &str, scope: &KnowledgeScope, cluster: Option<(&GraphStructure, usize, Option<&str>)>) -> Vec<String> {
        let mut topics = Vec::new();
        if let Some(meta) = self.options.store.get_meta(id).filter(|meta| !meta.title.is_empty()) {
            topics.push(meta.title.clone());
        }
        let Some((structure, cluster, label)) = cluster else {
            return topics;
        };
        topics.extend(non_empty(label).map(str::to_owned));
        let members: Vec<&String> = structure
            .ids
            .iter()
            .zip(&structure.cluster)
            .filter(|(member, own)| **own == cluster && self.visible_meta(member, scope).is_some())
            .map(|(member, _)| member)
            .collect();
        let mut counts: IndexMap<String, (String, usize)> = IndexMap::new();
        for member in &members {
            for concept in self.options.graph.concepts_of_entry(member, scope) {
                if has_type(NON_TOPIC_CONCEPT_TYPES, &concept.r#type) {
                    continue;
                }
                counts.entry(concept.id).or_insert((concept.name, 0)).1 += 1;
            }
        }
        topics.extend(counts.into_values().filter(|(_, count)| count * 2 > members.len()).map(|(name, _)| name));
        topics
    }

    /// The cluster each of `entry_ids` (entries one save just created) joins, by its nearest drawn neighbours in the latest similarity graph for
    /// `scope` (entries of the same save aside); `None` when it has no vectors yet, no graph was drawn yet (one is then drawn in the background), or its
    /// neighbours are a singleton or none. Never waits: it reads what is already drawn.
    pub fn clusters_for_saved(&self, entry_ids: &[String], scope: &KnowledgeScope) -> IndexMap<String, Option<KnowledgeClusterRef>> {
        let mut out: IndexMap<String, Option<KnowledgeClusterRef>> = entry_ids.iter().map(|id| (id.clone(), None)).collect();
        let Some(vectors) = self.vectors().filter(|_| !entry_ids.is_empty()) else {
            return out;
        };
        let Some(structure) = self.latest_structure(scope, &*vectors.index) else {
            self.draw_in_background(scope, &*vectors.index);
            return out;
        };
        let exclude: HashSet<&str> = entry_ids.iter().map(String::as_str).collect();
        for (id, joined) in &mut out {
            if let Some(own) = vectors.index.entry_vector(id) {
                let cluster = cluster_of(&structure, id, &own, &*vectors.index, vectors.thresholds.minimum, &exclude);
                *joined = self.cluster_ref(&structure, cluster, scope);
            }
        }
        out
    }

    /// The latest graph drawn for `scope` with the current model, while every drawn entry that still exists is still in scope (otherwise its labels
    /// could name what the caller no longer sees).
    fn latest_structure(&self, scope: &KnowledgeScope, index: &dyn KnowledgeVectorIndex) -> Option<Rc<GraphStructure>> {
        let key = draw_key(scope, index);
        let structure = self.latest.borrow().get(&key)?.structure.clone();
        for id in &structure.ids {
            if self.options.store.get_meta(id).is_some_and(|meta| !entry_in_scope(&meta, scope)) {
                // Stale, not evicted: a new one may be drawn in the background at once.
                self.background_draws.borrow_mut().shift_remove(&key);
                return None;
            }
        }
        Some(structure)
    }

    /// Draw the default similarity graph for `scope` after the current turn of the event loop (so the read that asked returns first), once at a time
    /// per scope and model; what it draws becomes the latest graph novelty and saves read.
    fn draw_in_background(&self, scope: &KnowledgeScope, index: &dyn KnowledgeVectorIndex) {
        let key = draw_key(scope, index);
        if self.drawing.borrow().contains_key(&key) {
            return;
        }
        // Bounded: a scope drawn lately is not drawn again (its latest graph may have made room for other scopes') until the vectors or the concept graph
        // move, or a while has passed.
        let at = self.options.now.as_ref().map_or_else(time::now_ms, |now| now());
        let generation = index.generation();
        let revision = self.options.graph.revision();
        let lately = self
            .background_draws
            .borrow()
            .get(&key)
            .is_some_and(|last| at - last.at < BACKGROUND_REDRAW_MS && last.generation == generation && last.revision == revision);
        if lately {
            return;
        }
        remember_last(&mut self.background_draws.borrow_mut(), key.clone(), BackgroundDraw { at, generation, revision }, BACKGROUND_DRAWS_MAX);
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let (scope, drawn_key) = (scope.clone(), key.clone());
        let drawn = rt::spawn(async move {
            rt::promise::tick().await;
            this.graph(KnowledgeSimilarityGraphOptions::default(), &scope).await;
            this.drawing.borrow_mut().shift_remove(&drawn_key);
        });
        self.drawing.borrow_mut().insert(key, drawn);
    }

    /// Resolves once the similarity graphs drawn in the background have been drawn (tests, shutdown).
    pub async fn idle(&self) {
        loop {
            let drawing: Vec<Promise<()>> = self.drawing.borrow().values().cloned().collect();
            if drawing.is_empty() {
                return;
            }
            rt::promise::all_settled(drawing).await;
        }
    }

    fn remember(&self, scope: &KnowledgeScope, index: &dyn KnowledgeVectorIndex, seq: u64, structure: Rc<GraphStructure>) {
        let key = draw_key(scope, index);
        let mut latest = self.latest.borrow_mut();
        if latest.get(&key).is_some_and(|previous| previous.seq > seq) {
            return;
        }
        remember_last(&mut latest, key, LatestGraph { seq, structure }, LATEST_SIZE);
    }

    // R6: near-duplicates on save

    /// For each of `entry_ids` (entries one save just created) that has vectors: up to 3 entries `scope` lets through, not among `entry_ids`, at cosine
    /// ≥ the model's `duplicate` threshold whose text is a near-copy of its own, closest first. Entries without vectors (not embedded within the
    /// save's wait) get an empty list.
    pub fn similar_for_saved(&self, entry_ids: &[String], scope: &KnowledgeScope) -> IndexMap<String, Vec<KnowledgeSavedSimilar>> {
        let mut out: IndexMap<String, Vec<KnowledgeSavedSimilar>> = entry_ids.iter().map(|id| (id.clone(), vec![])).collect();
        let Some(vectors) = self.vectors().filter(|_| !entry_ids.is_empty()) else {
            return out;
        };
        let exclude: HashSet<&str> = entry_ids.iter().map(String::as_str).collect();
        let pool: OnceCell<Vec<(Rc<KnowledgeEntryMeta>, Rc<[f32]>)>> = OnceCell::new();
        for (id, similar) in &mut out {
            let Some(own) = vectors.index.entry_vector(id) else {
                continue;
            };
            let pool = pool.get_or_init(|| {
                let embedded = vectors.index.embedded_ids();
                let others = embedded.iter().filter(|other| !exclude.contains(other.as_str()));
                others.filter_map(|other| Some((self.visible_meta(other, scope)?, vectors.index.entry_vector(other)?))).collect()
            });
            let mut close: Vec<Neighbour> = Vec::new();
            for (meta, vector) in pool {
                let similarity = dot(&own, vector);
                if similarity >= vectors.thresholds.duplicate && self.near_copy(id, &meta.id) {
                    close.push(Neighbour { meta: meta.clone(), similarity });
                }
            }
            sort::sort_by(&mut close, closest_first);
            *similar = close
                .into_iter()
                .take(KNOWLEDGE_SAVE_SIMILAR_MAX)
                .map(|Neighbour { meta, similarity }| KnowledgeSavedSimilar {
                    entry_id: meta.id.clone(),
                    title: meta.title.clone(),
                    similarity: round(similarity),
                    citation: knowledge_citation(&*meta),
                })
                .collect();
        }
        out
    }

    // R7: the similarity graph

    /// The similarity layer (spec R7) over the entries `scope` lets through: the most recent `limit` embedded ones as nodes; each node's top-`k`
    /// neighbours (cosine ≥ `minimum`) as edges, plus a maximum spanning forest over each node's top-max(k, 8) neighbours (`tree: true`); clusters =
    /// modularity communities (`communities`) over each non-survey node's top-4 non-survey neighbours weighted by `cluster_weight`, an oversize one
    /// found again over its own links ([`CLUSTER_SPLIT_MIN`]), each survey then joining the one its top-4 weigh most in; largest first, labelled and
    /// given their concepts by `cluster_labels`. Every edge carries the concepts its two entries share; two drawn entries that contradict each other
    /// (`find_contradictions`) are joined by an edge marked `contradicts` (added, not part of the forest, when they were not neighbours). Cached per
    /// algorithm, scope, k, index generation, graph revision, pair checks and drawn entries (which `limit` decides); yields to the event loop while it
    /// computes. Dropping the future does not stop a computation others share.
    pub async fn graph(&self, query: KnowledgeSimilarityGraphOptions, scope: &KnowledgeScope) -> KnowledgeSimilarityGraphResponse {
        let store = &self.options.store;
        let k = clamp(query.k, KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_K, 1, KNOWLEDGE_SIMILARITY_GRAPH_MAX_K);
        let limit = clamp(query.limit, KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_NODES, 1, KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES);
        let visible: Vec<Rc<KnowledgeEntryMeta>> = store.list_meta().iter().filter(|meta| entry_in_scope(meta, scope)).cloned().collect();
        let entries = visible.len() as i64;
        let Some(vectors) = self.vectors() else {
            return KnowledgeSimilarityGraphResponse { totals: KnowledgeSimilarityGraphTotals { entries, embedded: 0 }, ..Default::default() };
        };

        let embedded_list = vectors.index.embedded_ids();
        let embedded_ids: HashSet<&str> = embedded_list.iter().map(String::as_str).collect();
        let mut kept: Vec<Rc<KnowledgeEntryMeta>> = visible.into_iter().filter(|meta| embedded_ids.contains(meta.id.as_str())).collect();
        sort::sort_by(&mut kept, |a, b| newest_first(a, b));
        let embedded = kept.len();
        kept.truncate(limit);
        let mut fingerprint = crypto::sha256();
        for meta in &kept {
            fingerprint.push(format!("{}\0{}\0{}\u{1}", meta.id, meta.updated_at, meta.title));
        }
        let key = json::stringify(&json!([
            GRAPH_ALGORITHM,
            scope_key(scope),
            k,
            vectors.index.model_id(),
            vectors.thresholds,
            vectors.index.generation(),
            self.options.graph.revision(),
            self.options.pair_checks_revision.as_ref().map_or(0, |revision| revision()),
            self.cluster_labels_revision(),
            fingerprint.digest_base64(),
        ]));

        let cached = self.graph_cache.borrow_mut().shift_remove(&key);
        let cached = cached.unwrap_or_else(|| {
            let seq = self.seq.get() + 1;
            self.seq.set(seq);
            let drawing =
                compute_graph(self.options.clone(), self.cluster_names.clone(), kept, k, vectors.index.clone(), vectors.thresholds, scope.clone());
            CachedGraph { seq, structure: rt::spawn(async move { Rc::new(drawing.await) }) }
        });
        let (seq, structure) = (cached.seq, cached.structure.clone());
        // Most recently used last.
        remember_last(&mut self.graph_cache.borrow_mut(), key, cached, GRAPH_CACHE_SIZE);
        let built = structure.await;
        self.remember(scope, &*vectors.index, seq, built.clone());
        // Names are asked for from the unscoped default draw only (the one linking's rounds refresh): a scoped draw, or another `k` or `limit`, cuts the
        // clusters differently.
        let names = self.cluster_names.borrow().clone();
        if let Some(names) = names
            && !built.unnamed.is_empty()
            && unscoped(scope)
            && k == KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_K
            && limit == KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_NODES
        {
            names.request(&built.unnamed);
        }

        // An entry deleted or moved out of view while the graph was computed is left out, with its edges.
        let mut nodes: Vec<KnowledgeSimilarityNode> = Vec::with_capacity(built.ids.len());
        for (i, id) in built.ids.iter().enumerate() {
            let Some(meta) = self.visible_meta(id, scope) else {
                continue;
            };
            nodes.push(KnowledgeSimilarityNode {
                id: id.clone(),
                title: meta.title.clone(),
                kind: meta.kind.clone(),
                author: meta.author.clone(),
                handle: meta.handle.clone(),
                saved_at: meta.saved_at.clone(),
                collections: visible_collections(&meta, scope),
                cluster: built.cluster[i] as i64,
                degree: built.degree[i],
            });
        }
        let edges = if nodes.len() == built.ids.len() {
            built.edges.clone()
        } else {
            let drawn: HashSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
            built.edges.iter().filter(|edge| drawn.contains(edge.from.as_str()) && drawn.contains(edge.to.as_str())).cloned().collect()
        };
        let clusters = built.clusters.iter().enumerate();
        KnowledgeSimilarityGraphResponse {
            nodes,
            edges,
            clusters: clusters.map(|(i, cluster)| KnowledgeSimilarityCluster { label: self.cluster_label(&built, i, scope), ..cluster.clone() }).collect(),
            truncated: embedded > limit,
            totals: KnowledgeSimilarityGraphTotals { entries, embedded: embedded as i64 },
        }
    }

    /// A drawn cluster's label as `scope` may see it: an LLM label only while every entry it was named from is still visible (an entry may have moved
    /// out of view since the graph was drawn), else the concept label.
    fn cluster_label(&self, structure: &GraphStructure, cluster: usize, scope: &KnowledgeScope) -> Option<String> {
        if let Some(sources) = &structure.label_sources[cluster]
            && sources.iter().any(|id| hidden(&*self.options.store, id, scope))
        {
            return structure.concept_labels[cluster].clone();
        }
        structure.clusters[cluster].label.clone()
    }

    /// A cluster as entries name it ([`cluster_of`]'s), labelled as `scope` may see it; `None` for a singleton or none.
    fn cluster_ref(&self, structure: &GraphStructure, cluster: Option<usize>, scope: &KnowledgeScope) -> Option<KnowledgeClusterRef> {
        let cluster = cluster?;
        let size = structure.clusters.get(cluster)?.size;
        (size >= 2).then(|| KnowledgeClusterRef { label: self.cluster_label(structure, cluster, scope), size })
    }
}

/// An entry exists but `scope` does not let it through.
fn hidden(store: &dyn KnowledgeSimilarityStore, id: &str, scope: &KnowledgeScope) -> bool {
    store.get_meta(id).is_some_and(|meta| !entry_in_scope(&meta, scope))
}

/// The key of the latest graph and the background draws: a scope and the model.
fn draw_key(scope: &KnowledgeScope, index: &dyn KnowledgeVectorIndex) -> String {
    json::stringify(&json!([scope_key(scope), index.model_id()]))
}

fn cosine(index: &dyn KnowledgeVectorIndex, own: &[f32], other: &str) -> Option<f64> {
    index.entry_vector(other).map(|vector| dot(own, &vector))
}

/// The dot product of two rows of one length, in four running sums: several times faster than one, and the sum TS makes.
fn row_dot(a: &[f32], b: &[f32]) -> f64 {
    let (a4, a_rest) = a.as_chunks::<4>();
    let (b4, b_rest) = b.as_chunks::<4>();
    let mut sums = [0.0f64; 4];
    for (x, y) in a4.iter().zip(b4) {
        for d in 0..4 {
            sums[d] += f64::from(x[d]) * f64::from(y[d]);
        }
    }
    for (x, y) in a_rest.iter().zip(b_rest) {
        sums[0] += f64::from(*x) * f64::from(*y);
    }
    sums[0] + sums[1] + sums[2] + sums[3]
}

/// Each node's best `size` neighbours, best first (earlier offers win ties).
struct Nearest {
    size: usize,
    index: Vec<usize>,
    sim: Vec<f64>,
    count: Vec<usize>,
}
impl Nearest {
    fn new(n: usize, size: usize) -> Self {
        Self { size, index: vec![0; n * size], sim: vec![0.0; n * size], count: vec![0; n] }
    }
    fn offer(&mut self, node: usize, other: usize, similarity: f64) {
        let base = node * self.size;
        let mut at = self.count[node];
        if at < self.size {
            self.count[node] = at + 1;
        } else if similarity > self.sim[base + self.size - 1] {
            at = self.size - 1;
        } else {
            return;
        }
        while at > 0 && self.sim[base + at - 1] < similarity {
            self.sim[base + at] = self.sim[base + at - 1];
            self.index[base + at] = self.index[base + at - 1];
            at -= 1;
        }
        self.sim[base + at] = similarity;
        self.index[base + at] = other;
    }
    /// A node's neighbours, best first, each with its similarity.
    fn of(&self, node: usize) -> impl Iterator<Item = (usize, f64)> + '_ {
        let base = node * self.size;
        (base..base + self.count[node]).map(|at| (self.index[at], self.sim[at]))
    }
}

/// An edge being drawn; `a` < `b`.
#[derive(Clone, Copy)]
struct DrawnEdge {
    a: usize,
    b: usize,
    similarity: f64,
    tree: bool,
    contradicts: bool,
}
fn strongest_first(x: &DrawnEdge, y: &DrawnEdge) -> Ordering {
    larger(x.similarity, y.similarity).then(x.a.cmp(&y.a)).then(x.b.cmp(&y.b))
}

/// The nodes of each community, by the community's first node.
fn members_of(community: &[usize]) -> IndexMap<usize, Vec<usize>> {
    let mut members: IndexMap<usize, Vec<usize>> = IndexMap::new();
    for (node, own) in community.iter().enumerate() {
        members.entry(*own).or_default().push(node);
    }
    members
}

async fn compute_graph(
    options: KnowledgeSimilarityOptions,
    cluster_names: Rc<RefCell<Option<Rc<dyn KnowledgeClusterLabelsPort>>>>,
    kept: Vec<Rc<KnowledgeEntryMeta>>,
    k: usize,
    index: Rc<dyn KnowledgeVectorIndex>,
    thresholds: KnowledgeVectorThresholds,
    scope: KnowledgeScope,
) -> GraphStructure {
    let pause = yielder();
    let graph = &options.graph;
    let mut drawn: Vec<Rc<KnowledgeEntryMeta>> = Vec::with_capacity(kept.len());
    let mut rows: Vec<Rc<[f32]>> = Vec::with_capacity(kept.len());
    for meta in kept {
        if let Some(vector) = index.entry_vector(&meta.id) {
            drawn.push(meta);
            rows.push(vector);
        }
    }
    let n = drawn.len();
    let dims = rows.iter().map(|row| row.len()).max().unwrap_or(0);
    let mut packed = vec![0f32; n * dims];
    for (i, row) in rows.iter().enumerate() {
        packed[i * dims..i * dims + row.len()].copy_from_slice(row);
    }
    let row = |i: usize| &packed[i * dims..(i + 1) * dims];

    // Each node's best `keep` neighbours at or above `minimum`; and, for the clusters, its best `CLUSTER_NEIGHBOURS` among the entries that are not
    // surveys.
    let mut top = Nearest::new(n, k.max(TREE_CANDIDATES));
    let mut near = Nearest::new(n, CLUSTER_NEIGHBOURS);
    // A survey (a synthesis, a map or audit note) is close to every topic it surveys: as a link it would glue them into one cluster. Clusters are found
    // without them, then each joins its own.
    let mut survey: Vec<bool> = drawn.iter().map(|meta| is_survey_entry(&meta.kind, &meta.title)).collect();
    if survey.iter().all(|survey| *survey) {
        survey.fill(false);
    }
    let minimum = thresholds.minimum;
    for i in 0..n {
        for j in i + 1..n {
            let similarity = row_dot(row(i), row(j));
            if similarity < minimum {
                continue;
            }
            top.offer(i, j, similarity);
            top.offer(j, i, similarity);
            if !survey[j] {
                near.offer(i, j, similarity);
            }
            if !survey[i] {
                near.offer(j, i, similarity);
            }
        }
        pause().await;
    }

    // k-NN edges, then the maximum spanning forest over the wider candidate set; the links the clusters are found over (each non-survey node's nearest
    // `CLUSTER_NEIGHBOURS` non-survey ones, weighted).
    let pair_key = |x: usize, y: usize| if x < y { x * n + y } else { y * n + x };
    let mut edges: IndexMap<usize, DrawnEdge> = IndexMap::new();
    let mut candidates: IndexMap<usize, DrawnEdge> = IndexMap::new();
    let mut links: IndexMap<usize, WeightedEdge> = IndexMap::new();
    for i in 0..n {
        for (r, (j, similarity)) in top.of(i).enumerate() {
            let pair = DrawnEdge { a: i.min(j), b: i.max(j), similarity, tree: false, contradicts: false };
            let key = pair_key(i, j);
            if r < k {
                edges.entry(key).or_insert(pair);
            }
            candidates.entry(key).or_insert(pair);
        }
        if survey[i] {
            continue;
        }
        for (j, similarity) in near.of(i) {
            links.entry(pair_key(i, j)).or_insert_with(|| WeightedEdge { a: i.min(j), b: i.max(j), weight: cluster_weight(similarity, minimum) });
        }
    }
    let mut forest = UnionFind::new(n);
    let mut ordered: Vec<DrawnEdge> = candidates.into_values().collect();
    sort::sort_by(&mut ordered, strongest_first);
    for pair in ordered {
        if forest.union(pair.a, pair.b) {
            edges.entry(pair_key(pair.a, pair.b)).or_insert(pair).tree = true;
        }
    }
    pause().await;

    // Contradicting entries: their edge marked, or added when they were not neighbours.
    let position: HashMap<String, usize> = drawn.iter().enumerate().map(|(i, meta)| (meta.id.clone(), i)).collect();
    let contradictions = {
        let pair_checks = options.pair_checks.as_ref().and_then(|read| read());
        find_contradictions(FindContradictionsOptions {
            graph: graph.as_ref(),
            scope: &scope,
            pair_checks: pair_checks.as_deref(),
            accept: &|id| position.contains_key(id),
            entry_id: None,
            entry_meta: Some(&|id| options.store.get_meta(id)),
        })
    };
    for found in contradictions.values() {
        let (Some(&x), Some(&y)) = (position.get(&found.a), position.get(&found.b)) else {
            continue;
        };
        edges
            .entry(pair_key(x, y))
            .or_insert_with(|| DrawnEdge { a: x.min(y), b: x.max(y), similarity: dot(row(x), row(y)), tree: false, contradicts: true })
            .contradicts = true;
    }
    // Concepts each drawn entry links to (every one visible: the entry is).
    let concepts: Vec<Vec<KnowledgeConceptRef>> = drawn.iter().map(|meta| graph.concepts_of_entry(&meta.id, &scope)).collect();
    let concept_sets: Vec<HashSet<&str>> = concepts.iter().map(|list| list.iter().map(|concept| concept.id.as_str()).collect()).collect();
    pause().await;

    // Clusters: modularity communities over those links; largest first, then the newest member.
    let mut degree = vec![0i64; n];
    for edge in edges.values() {
        degree[edge.a] += 1;
        degree[edge.b] += 1;
    }
    let links: Vec<WeightedEdge> = links.into_values().collect();
    let mut community = communities(n, &links, Some(&pause)).await;
    // A community holding a large share of the entries is found again over its own links: on the whole graph modularity cannot tell its topics apart
    // (its resolution limit).
    let oversize = (CLUSTER_SPLIT_MIN as f64).max(CLUSTER_SPLIT_SHARE * n as f64);
    let mut fresh = n;
    for group in members_of(&community).into_values() {
        if group.len() as f64 <= oversize {
            continue;
        }
        let local: HashMap<usize, usize> = group.iter().enumerate().map(|(at, node)| (*node, at)).collect();
        let inner: Vec<WeightedEdge> =
            links.iter().filter_map(|link| Some(WeightedEdge { a: *local.get(&link.a)?, b: *local.get(&link.b)?, weight: link.weight })).collect();
        let parts = communities(group.len(), &inner, Some(&pause)).await;
        // Kept whole when its parts are still bound by much of its link weight: one topic, not several.
        let (mut across, mut within) = (0.0, 0.0);
        for link in &inner {
            if parts[link.a] == parts[link.b] {
                within += link.weight;
            } else {
                across += link.weight;
            }
        }
        if across >= CLUSTER_SPLIT_MAX_ACROSS * (across + within) {
            continue;
        }
        for (node, part) in group.iter().zip(&parts) {
            community[*node] = fresh + part;
        }
        fresh += group.len();
    }
    // Each survey joins the community its nearest non-survey entries weigh most in (the nearest's on a tie).
    for i in 0..n {
        if !survey[i] || near.count[i] == 0 {
            continue;
        }
        let mut weight: IndexMap<usize, f64> = IndexMap::new();
        for (j, similarity) in near.of(i) {
            *weight.entry(community[j]).or_insert(0.0) += cluster_weight(similarity, minimum);
        }
        let mut most = 0.0;
        for (c, total) in weight {
            if total > most {
                community[i] = c;
                most = total;
            }
        }
    }
    let mut groups: Vec<Vec<usize>> = members_of(&community).into_values().collect();
    groups.sort_by(|x, y| y.len().cmp(&x.len()).then_with(|| x[0].cmp(&y[0])));
    let mut cluster = vec![0; n];
    for (id, group) in groups.iter().enumerate() {
        for i in group {
            cluster[*i] = id;
        }
    }
    pause().await;
    let named = cluster_labels(&groups, &drawn, &concepts);
    // LLM topic names where there are some (`connect_cluster_labels`), with the entries they were named from; the rest are asked for by `graph` (the
    // unscoped default draw only).
    let names = cluster_names.borrow().clone();
    let mut unnamed: Vec<Vec<String>> = Vec::new();
    let mut label_sources: Vec<Option<Rc<[String]>>> = vec![None; groups.len()];
    let mut concept_labels: Vec<Option<String>> = Vec::with_capacity(groups.len());
    let mut clusters: Vec<KnowledgeSimilarityCluster> = Vec::with_capacity(groups.len());
    for (id, (mut group, NamedCluster { label: concept_label, concepts: best })) in groups.into_iter().zip(named).enumerate() {
        let size = group.len() as i64;
        let mut label = concept_label.clone();
        if let Some(names) = &names {
            // Most central first.
            group.sort_by(|x, y| degree[*y].cmp(&degree[*x]).then(x.cmp(y)));
            let members: Vec<String> = group.iter().map(|i| drawn[*i].id.clone()).collect();
            match names.label_for(&members, &|entry_id| hidden(&*options.store, entry_id, &scope)) {
                Some(topic) => {
                    label = Some(topic.label);
                    label_sources[id] = Some(topic.sources);
                }
                None => unnamed.push(members),
            }
        }
        concept_labels.push(concept_label);
        clusters.push(KnowledgeSimilarityCluster { id: id as i64, size, label, concepts: (!best.is_empty()).then_some(best) });
    }

    let mut edges: Vec<DrawnEdge> = edges.into_values().collect();
    sort::sort_by(&mut edges, strongest_first);
    let edges = edges
        .into_iter()
        .map(|edge| {
            let shared = concept_sets[edge.a].intersection(&concept_sets[edge.b]).count() as i64;
            KnowledgeSimilarityEdge {
                from: drawn[edge.a].id.clone(),
                to: drawn[edge.b].id.clone(),
                similarity: round(edge.similarity),
                tree: edge.tree,
                shared_concepts: (shared > 0).then_some(shared),
                contradicts: edge.contradicts.then_some(true),
            }
        })
        .collect();
    GraphStructure {
        ids: drawn.iter().map(|meta| meta.id.clone()).collect(),
        position,
        cluster,
        degree,
        edges,
        clusters,
        label_sources,
        concept_labels,
        unnamed,
    }
}

/// The first of the largest counts.
fn most_counted<T>(counts: impl IntoIterator<Item = (T, usize)>) -> Option<T> {
    counts.into_iter().reduce(|x, y| if y.1 > x.1 { y } else { x }).map(|(value, _)| value)
}

/// What [`cluster_labels`] answers for a cluster.
struct NamedCluster {
    label: Option<String>,
    concepts: Vec<KnowledgeConceptRef>,
}

/// A label and up to [`CLUSTER_CONCEPTS_MAX`] concepts per cluster (`None` and none for singletons, or when nothing names it); no two labels alike where
/// that can be helped:
///
/// 1. Concepts, by name (one name can be several concepts, e.g. "App Store" as a Channel and a Platform), linked to at least two of the cluster's
///    entries, never a Person, Organization or Company (who wrote or published an entry is not what it is about). Each scores coverage × √precision —
///    the share of the cluster linked to it times the root of the share of its drawn entries that are in the cluster — so a concept spread over the
///    whole graph names no cluster it is merely common in, and a rare one on two entries does not beat one on most of them. Best scores are taken first
///    across every cluster; a cluster whose best is taken gets its next.
/// 2. Else its most distinctive title words ([`title_labels`]), the first not taken.
/// 3. Else a taken label (its best concept, then title words) rather than none.
///
/// A cluster's `concepts` are those same concept names, best score first — the one its label names leading — each as the concept of that name most of
/// the cluster's entries link to.
fn cluster_labels(groups: &[Vec<usize>], drawn: &[Rc<KnowledgeEntryMeta>], concepts_of: &[Vec<KnowledgeConceptRef>]) -> Vec<NamedCluster> {
    /// An entry's concepts of one name.
    struct EntryName<'a> {
        name: String,
        refs: Vec<&'a KnowledgeConceptRef>,
    }
    let named: Vec<IndexMap<String, EntryName>> = concepts_of
        .iter()
        .map(|list| {
            let mut names: IndexMap<String, EntryName> = IndexMap::new();
            for concept in list {
                if has_type(NON_TOPIC_CONCEPT_TYPES, &concept.r#type) {
                    continue;
                }
                let key = label_key(&concept.name);
                if key.is_empty() {
                    continue;
                }
                names.entry(key).or_insert_with(|| EntryName { name: one_line(&concept.name), refs: vec![] }).refs.push(concept);
            }
            names
        })
        .collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    for key in named.iter().flat_map(IndexMap::keys) {
        *df.entry(key).or_insert(0) += 1;
    }

    /// A concept name in a cluster.
    #[derive(Default)]
    struct InCluster<'a> {
        count: usize,
        spellings: IndexMap<&'a str, usize>,
        concepts: IndexMap<&'a str, (&'a KnowledgeConceptRef, usize)>,
    }
    struct Offer<'a> {
        cluster: usize,
        key: &'a str,
        name: &'a str,
        concept: &'a KnowledgeConceptRef,
        count: usize,
        score: f64,
    }
    let mut offers: Vec<Offer> = Vec::new();
    for (cluster, group) in groups.iter().enumerate() {
        if group.len() < 2 {
            continue;
        }
        let mut in_cluster: IndexMap<&str, InCluster> = IndexMap::new();
        for i in group {
            for (key, EntryName { name, refs }) in &named[*i] {
                let seen = in_cluster.entry(key).or_default();
                seen.count += 1;
                *seen.spellings.entry(name).or_insert(0) += 1;
                for concept in refs {
                    seen.concepts.entry(&concept.id).or_insert((concept, 0)).1 += 1;
                }
            }
        }
        for (key, InCluster { count, spellings, concepts }) in in_cluster {
            if count < 2 {
                continue;
            }
            // Named as its entries spell it most, and as the concept most of them link to (first seen on a tie).
            let (Some(name), Some(concept)) = (most_counted(spellings), most_counted(concepts.into_values())) else {
                continue;
            };
            let score = (count as f64 / group.len() as f64) * (count as f64 / df[key] as f64).sqrt();
            offers.push(Offer { cluster, key, name, concept, count, score });
        }
    }
    sort::sort_by(&mut offers, |x, y| {
        larger(x.score, y.score)
            .then_with(|| y.count.cmp(&x.count))
            .then_with(|| x.cluster.cmp(&y.cluster))
            .then_with(|| str16::len(x.name).cmp(&str16::len(y.name)))
            .then_with(|| str16::compare(x.key, y.key))
    });

    let mut labels: Vec<Option<String>> = vec![None; groups.len()];
    let mut taken: HashSet<String> = HashSet::new();
    for offer in &offers {
        if labels[offer.cluster].is_none() && !taken.contains(offer.key) {
            labels[offer.cluster] = Some(offer.name.to_owned());
            taken.insert(offer.key.to_owned());
        }
    }
    let titles: OnceCell<TitleStats> = OnceCell::new();
    for (cluster, group) in groups.iter().enumerate() {
        if group.len() < 2 || labels[cluster].is_some() {
            continue;
        }
        let options = title_labels(group, titles.get_or_init(|| TitleStats::new(drawn)));
        let label = options
            .iter()
            .find(|option| !taken.contains(&label_key(option)))
            .map(String::as_str)
            .or_else(|| offers.iter().find(|offer| offer.cluster == cluster).map(|offer| offer.name))
            .or_else(|| options.first().map(String::as_str));
        if let Some(label) = label {
            taken.insert(label_key(label));
            labels[cluster] = Some(label.to_owned());
        }
    }

    let mut concepts: Vec<Vec<&KnowledgeConceptRef>> = vec![vec![]; groups.len()];
    for offer in &offers {
        concepts[offer.cluster].push(offer.concept);
    }
    labels
        .into_iter()
        .zip(concepts)
        .map(|(label, mut list)| {
            let key = label.as_deref().map(label_key);
            if let Some(lead) = key.and_then(|key| list.iter().position(|concept| label_key(&concept.name) == key)) {
                list[..=lead].rotate_right(1);
            }
            NamedCluster { label, concepts: list.into_iter().take(CLUSTER_CONCEPTS_MAX).cloned().collect() }
        })
        .collect()
}

/// The entry's cluster in `structure` (its index): its own when drawn, else the one most of its nearest drawn neighbours (cosine ≥ `minimum`, up to
/// [`CLUSTER_NEIGHBOURS`], `exclude` aside) are in, the nearest's on a tie.
fn cluster_of(
    structure: &GraphStructure,
    id: &str,
    own: &[f32],
    index: &dyn KnowledgeVectorIndex,
    minimum: f64,
    exclude: &HashSet<&str>,
) -> Option<usize> {
    if let Some(at) = structure.position.get(id) {
        return Some(structure.cluster[*at]);
    }
    let mut near: Vec<(usize, f64)> = Vec::new();
    for (other, cluster) in structure.ids.iter().zip(&structure.cluster) {
        if exclude.contains(other.as_str()) || other == id {
            continue;
        }
        if let Some(similarity) = cosine(index, own, other)
            && similarity >= minimum
        {
            near.push((*cluster, similarity));
        }
    }
    sort::sort_by(&mut near, |a, b| larger(a.1, b.1));
    // Map order is the order the neighbours were met in, nearest first: a tie keeps the nearest's.
    let mut votes: IndexMap<usize, usize> = IndexMap::new();
    for (cluster, _) in near.into_iter().take(CLUSTER_NEIGHBOURS) {
        *votes.entry(cluster).or_insert(0) += 1;
    }
    most_counted(votes)
}

/// A cluster's title-word labels, best first: pairs of its three most distinctive title tokens (numbers aside) — frequency in the cluster's titles over
/// frequency in every drawn title, tokens shared by at least two of its titles first (one title's word does not name a group) — then single tokens.
/// Each token is written as the word its titles use most for it (first seen on a tie).
fn title_labels(group: &[usize], TitleStats { tokens, df }: &TitleStats) -> Vec<String> {
    struct Token<'a> {
        token: &'a str,
        tf: usize,
        score: f64,
        words: IndexMap<&'a str, usize>,
    }
    let mut in_cluster: IndexMap<&str, (usize, IndexMap<&str, usize>)> = IndexMap::new();
    for i in group {
        for (token, word) in &tokens[*i] {
            if re!(r"^\p{N}+$", "u").test(token) {
                continue; // "día 1" and "7 días" are not about 1
            }
            let (tf, words) = in_cluster.entry(token).or_default();
            *tf += 1;
            *words.entry(word).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<Token> = in_cluster
        .into_iter()
        .map(|(token, (tf, words))| Token { token, tf, score: tf as f64 / df.get(token).copied().unwrap_or(tf) as f64, words })
        .collect();
    sort::sort_by(&mut ranked, |a, b| {
        (b.tf >= 2)
            .cmp(&(a.tf >= 2))
            .then_with(|| larger(a.score, b.score))
            .then_with(|| b.tf.cmp(&a.tf))
            .then_with(|| str16::compare(a.token, b.token))
    });
    let words: Vec<&str> = ranked.into_iter().take(3).filter_map(|token| most_counted(token.words)).collect();
    match words[..] {
        [] => vec![],
        [first] => vec![first.to_owned()],
        [first, second] => vec![format!("{first} {second}"), first.to_owned(), second.to_owned()],
        [first, second, third, ..] => {
            let pairs = [(first, second), (first, third), (second, third)].map(|(x, y)| format!("{x} {y}"));
            pairs.into_iter().chain([first, second, third].map(str::to_owned)).collect()
        }
    }
}
