//! Port of apps/daemon/src/knowledge/search/search.ts
use super::concept_family_summaries::KnowledgeConceptFamilySummariesPort;
use super::concept_summaries::KnowledgeConceptSummariesPort;
use super::insights::{KnowledgeInsights, KnowledgeInsightsOptions};
use super::concept_family_summaries::FamilyCaller;
use super::concept_summaries::ConceptSummaryCaller;
use super::mentions::{FigurePattern, PhrasePattern, claim_figure};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KNOWLEDGE_GRAPH_MAX_NODES, KNOWLEDGE_SEARCH_DEFAULT_LIMIT, KNOWLEDGE_SEARCH_MAX_LIMIT, KNOWLEDGE_SEARCH_MAX_RESULTS, KNOWLEDGE_SIMILAR_MAX_EXAMPLES,
    KnowledgeCollection, KnowledgeConceptDetail, KnowledgeConceptHit, KnowledgeEntriesQuery, KnowledgeEntriesResponse, KnowledgeEntry,
    KnowledgeEntryDetail, KnowledgeEntryHit, KnowledgeEntryMatch, KnowledgeEntryMeta, KnowledgeEntrySummary, KnowledgeEntryTitle, KnowledgeErrorCode,
    KnowledgeGraphQuery, KnowledgeGraphResponse, KnowledgeHitConcept, KnowledgeItem, KnowledgeItemResponse, KnowledgeMatchBand, KnowledgeMatchPassage,
    KnowledgeMatchSignal, KnowledgeSearchFilters, KnowledgeSearchHit, KnowledgeSearchRequest, KnowledgeSearchResponse, KnowledgeSearchSort,
    KnowledgeVisibility, knowledge_citation,
};
use orq_config_3::config_pkg::is_knowledge_entry_id;
use orq_knowledge_linking_1::knowledge::ports::{
    KnowledgeEntryChange, KnowledgeEntryChangeKind, KnowledgePairChecksPort, KnowledgeStorePort, KnowledgeVectorHit, KnowledgeVectorIndex,
    KnowledgeVectorThresholds,
};
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger};
use orq_knowledge_search_1::knowledge::search::bm25::{Bm25Field, Bm25Index};
use orq_knowledge_search_1::knowledge::search::contradictions::{FindContradictionsOptions, find_contradictions, is_survey_entry};
use orq_knowledge_search_1::knowledge::search::facets::compute_knowledge_facets;
use orq_knowledge_search_1::knowledge::search::filters::{
    KnowledgeEntryFilter, entry_matches_filter, filter_key, parse_knowledge_filters, split_filter_list,
};
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphWalkOptions};
use orq_knowledge_search_1::knowledge::search::visibility::{
    KnowledgeScope, UNFILED, entry_in_scope, knowledge_scope, scope_collection_ids, visible_collections,
};
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarity, KnowledgeSimilarityOptions, KnowledgeSimilarityStore};
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedderSource;
use orq_knowledge_transfer_1::knowledge::search::text::{AnswerShape, DURATION, TextSpan, best_snippet, passage_score, tokenize};
use orq_knowledge_transfer_1::knowledge::search::vector_index::{InProcessVectorIndex, InProcessVectorIndexOptions, VectorEntryText};
use orq_knowledge_transfer_1::knowledge::store::store::KnowledgeStore;
use rt::events::Subscription;
use rt::{Deferred, LocalBoxFuture, Promise, Result, base64, buffer, crypto, date, intl, json, num, re, sort, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// What search needs from the store (the [`KnowledgeStore`] is one): the entries' metadata (its supertrait's `list_meta` and `get_meta`), and these.
#[async_trait(?Send)]
pub trait KnowledgeSearchStore: KnowledgeSimilarityStore {
    async fn get_entry(&self, id: &str) -> Result<Option<KnowledgeEntry>>;
    fn on_change(&self, listener: Rc<dyn Fn(&KnowledgeEntryChange)>) -> Subscription;
    /// The collections, in stored order.
    fn list_collections(&self) -> Vec<KnowledgeCollection>;
    /// A collection by id or by exact (case-insensitive, trimmed) name.
    fn resolve_collection(&self, reference: &str) -> Option<KnowledgeCollection>;
}
#[async_trait(?Send)]
impl KnowledgeSearchStore for KnowledgeStore {
    async fn get_entry(&self, id: &str) -> Result<Option<KnowledgeEntry>> {
        KnowledgeStorePort::get_entry(self, id).await
    }
    fn on_change(&self, listener: Rc<dyn Fn(&KnowledgeEntryChange)>) -> Subscription {
        KnowledgeStorePort::on_change(self, listener)
    }
    fn list_collections(&self) -> Vec<KnowledgeCollection> {
        KnowledgeStore::list_collections(self)
    }
    fn resolve_collection(&self, reference: &str) -> Option<KnowledgeCollection> {
        KnowledgeStore::resolve_collection(self, reference)
    }
}

/// Options of [`KnowledgeSearch::new`].
#[derive(Clone)]
pub struct KnowledgeSearchOptions {
    pub store: Rc<dyn KnowledgeSearchStore>,
    pub graph: Rc<KnowledgeGraph>,
    pub embedders: Rc<dyn KnowledgeEmbedderSource>,
    /// `knowledge_index_dir(appdir)`: the disposable vector cache.
    pub index_dir: String,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

pub const KNOWLEDGE_ENTRIES_DEFAULT_LIMIT: usize = 50;
pub const KNOWLEDGE_ENTRIES_MAX_LIMIT: usize = 200;
/// In UTF-16 units.
pub const KNOWLEDGE_QUERY_MAX: usize = 1_000;
const RELATED_LIMIT: usize = 8;
const CONCEPT_ENTRIES_LIMIT: usize = 50;
/// Ids of a concept detail's visible entries (`KnowledgeConceptDetail::entry_ids`), newest first.
const CONCEPT_ENTRY_IDS_LIMIT: usize = 2_000;
/// Candidates each signal list keeps.
const CANDIDATES: usize = 100;
const RRF_K: f64 = 60.0;
/// What each signal's list weighs when they are fused.
const WEIGHT_KEYWORD: f64 = 1.0;
const WEIGHT_MEANING: f64 = 1.0;
const WEIGHT_SIMILAR: f64 = 1.0;
const WEIGHT_EXPANSION: f64 = 0.5;
const WEIGHT_CONCEPT: f64 = 1.0;
/// MMR's trade-off between relevance and novelty.
const MMR_LAMBDA: f64 = 0.7;
/// Hits that bring up the other side of a checked disagreement ([`KnowledgeSearch::with_other_sides`]).
const OTHER_SIDE_WINDOW: usize = 10;
/// How far down the ranked list another side is found (it matched the query).
const OTHER_SIDE_REACH: usize = 40;
/// The share of the query (its words by BM25 idf) a disagreement's note must hold for its other side to be brought up.
const OTHER_SIDE_NOTED: f64 = 0.5;
/// Other sides one hit brings up.
const OTHER_SIDE_MAX: usize = 2;
/// A survey's share of its score when entries are ranked by relevance, unless the query asks for one.
const SURVEY_RANK: f64 = 0.75;
/// Query tokens that ask for a survey: a map, an audit, an overview, a synthesis of the base.
static SURVEY_QUERY_WORDS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let words = "map maps audit hub register index overview synthesis summary summaries contradiction contradictions playbook cross-links";
    tokenize(words).into_iter().collect()
});
/// What holding every query token adds to a chunk's cosine when the passage to show is chosen ([`query_passage`]).
const PASSAGE_TERMS_WEIGHT: f64 = 0.1;
/// The words a duration is said in, searched by keyword beside the words of a query that asks how long: "48 hours" holds no word of "how long to warm
/// up a new TikTok account", while Erikas's "as long as you have a new device" held the most.
static DURATION_TERMS: LazyLock<Vec<Vec<String>>> = LazyLock::new(|| tokenize("hours days weeks").into_iter().map(|term| vec![term]).collect());
/// Words the entries use for one thing a query names in any of them: "how many TikTok accounts per phone" is answered by "5 tiktok accounts on each
/// iphone" and "2–3 TikTok accounts maximum per device" ([`KnowledgeSearch::term_groups`]).
static QUERY_SYNONYMS: LazyLock<Vec<Vec<String>>> = LazyLock::new(|| vec![tokenize("phone iphone device smartphone handset")]);
/// By relevance, a query that asks how long ranks an entry that states no duration beside its subject ([`KnowledgeSearch::answers_duration`]) at this
/// share of its score: on the live base "how long to warm up a new TikTok account" put first Ema's "warm-up matters more than VPN", whose only duration
/// is when to check the account's country, above five posts that each state a warm-up length.
const NO_DURATION_RANK: f64 = 0.8;
/// A query word on at most this share of the entries is part of what it asks about (its subject), not of every result's topic.
const SUBJECT_MAX_SHARE: f64 = 0.15;
/// Recency half-life of the `recent` sort, in days.
const RECENCY_HALF_LIFE_DAYS: f64 = 90.0;
/// Body words of an example entry its keyword fallback searches with (beside its title).
const EXAMPLE_WORDS: usize = 60;
/// Expansion seeds named in a hit's `match.concepts`.
const MATCH_CONCEPTS: usize = 3;
const DAY_MS: f64 = 86_400_000.0;
/// Entries read at once when they are all loaded.
const LOAD_WORKERS: usize = 16;

fn invalid(message: impl Into<String>) -> rt::Error {
    KnowledgeError::new(KnowledgeErrorCode::Invalid, message).into()
}

/// One ranked entry of a search.
#[derive(Clone, Debug)]
struct Ranked {
    id: String,
    /// The RRF score.
    fused: f64,
    /// What it is ranked by: `fused`, boosted by recency for `recent`.
    rank: f64,
}

/// The decoded `next_cursor` of a search.
struct SearchCursor {
    /// Offset into the ranked entry list.
    offset: usize,
    /// Fingerprint of the request and the caller's visibility.
    fingerprint: String,
}

/// A query word as typed (lowercased) and its tokens.
struct QueryWord {
    word: String,
    tokens: Vec<String>,
}

/// What found the entries of a search, for its hits.
struct Signals {
    /// The query's words, each with its forms and synonyms in the entries.
    groups: Vec<Vec<String>>,
    words: Vec<QueryWord>,
    keyword: HashSet<String>,
    meaning: HashMap<String, KnowledgeVectorHit>,
    similar: HashMap<String, KnowledgeVectorHit>,
    similar_ids: HashSet<String>,
    expansion: HashSet<String>,
    expansion_seeds: HashMap<String, Vec<String>>,
    thresholds: Option<KnowledgeVectorThresholds>,
    /// The query asks how long or how many: a passage stating a duration, or a number, is preferred.
    shape: Option<AnswerShape>,
}

/// A concept a search found: its score and up to 3 of its entries.
struct ConceptItem {
    id: String,
    score: f64,
    entry_ids: Vec<String>,
}

/// The other side of a disagreement: its entry, its place, and how much of the query the note is about.
struct OtherSide {
    id: String,
    at: usize,
    noted: f64,
}

/// What [`KnowledgeSearch::connect_linking`] takes.
#[derive(Clone, Default)]
pub struct KnowledgeLinkingConnection {
    /// Linking's LLM pair checks.
    pub pair_checks: Option<Rc<dyn KnowledgePairChecksPort>>,
    /// Whether the re-linker has queued both entries of a link gap.
    pub link_gap_queued: Option<Rc<dyn Fn(&str, &str) -> bool>>,
}

/// Options of [`KnowledgeSearch::entry_detail`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeEntryDetailOptions {
    /// Answer the entry itself even when out of scope (a caller's own edit that moved it out of view).
    pub even_if_hidden: bool,
}

/// What [`KnowledgeSearch::connect_linking`] wired in; `revision` moves whenever the pair checks change. A connection's own `Rc`: a listener of a
/// replaced one moves only that one.
#[derive(Default)]
struct LinkingPorts {
    ports: KnowledgeLinkingConnection,
    revision: Cell<i64>,
    unsubscribe: RefCell<Option<Subscription>>,
}

/// Hybrid search and the read views over the knowledge base (spec "Querying", retrieval spec "Search"):
///
/// 1. embedding similarity over entry chunks (when the runtime is installed), through the [`KnowledgeVectorIndex`];
/// 2. BM25 over entries (title, body, author, handle) and concepts (name, aliases, attributes);
/// 3. a one-hop expansion through visible concepts;
/// 4. query by example (`similar_to` / `unlike`);
///
/// fused with reciprocal-rank fusion, then sorted, diversified (MMR) and paged. Every step is scoped by visibility and the request's filters while it
/// ranks. A new entry is searchable (text, and meaning once embedded) as soon as it is indexed, before linking. Without a runtime — or when the model
/// fails — search runs on BM25 and the graph alone.
pub struct KnowledgeSearch {
    store: Rc<dyn KnowledgeSearchStore>,
    graph: Rc<KnowledgeGraph>,
    logger: Rc<dyn KnowledgeLogger>,
    bodies: RefCell<IndexMap<String, Rc<str>>>,
    /// The openings of `bodies` that read views have shown ([`Self::opening_of`]); TS cuts one anew each time.
    openings: RefCell<HashMap<String, String>>,
    bm25: RefCell<Bm25Index>,
    vectors: Rc<InProcessVectorIndex>,
    ready: RefCell<Option<Promise<()>>>,
    /// Text indexing runs one task after another.
    text_chain: RefCell<Promise<()>>,
    unsubscribers: RefCell<Vec<Subscription>>,
    /// `index_entries` calls in flight, by their entries and versions.
    indexing: RefCell<HashMap<String, Promise<Result<()>>>>,
    /// Similar entries, possible duplicates, near-duplicates on save and the similarity graph.
    pub similarity: Rc<KnowledgeSimilarity>,
    /// Contradictions, bridges, single-source concepts and link gaps (phase 2 spec, "Insights").
    pub insights: Rc<KnowledgeInsights>,
    linking: RefCell<Rc<LinkingPorts>>,
    /// Neutral concept summaries (`concept_summaries.rs`).
    concept_summaries: RefCell<Option<Rc<dyn KnowledgeConceptSummariesPort>>>,
    /// Concept families with their names and summaries.
    concept_families: RefCell<Option<Rc<dyn KnowledgeConceptFamilySummariesPort>>>,
    /// Indexing outlives the call that starts it.
    this: Weak<Self>,
}
impl KnowledgeSearch {
    /// Nothing is indexed until [`Self::start`] (or the first call that waits for it).
    pub fn new(options: KnowledgeSearchOptions) -> Rc<Self> {
        let KnowledgeSearchOptions { store, graph, embedders, index_dir, logger } = options;
        let logger = logger.unwrap_or_else(rt::console::console);
        let vectors = InProcessVectorIndex::new(InProcessVectorIndexOptions { embedders, index_dir, logger: Some(logger.clone()) });
        Rc::new_cyclic(|this: &Weak<Self>| {
            let index: Rc<dyn Fn() -> Option<Rc<dyn KnowledgeVectorIndex>>> = {
                let vectors = vectors.clone();
                Rc::new(move || Some(vectors.clone()))
            };
            let summary: Rc<dyn Fn(&KnowledgeEntryMeta, &KnowledgeScope) -> KnowledgeEntrySummary> = {
                let this = this.clone();
                Rc::new(move |meta, scope| this.upgrade().map(|search| search.summary(meta, scope, None)).unwrap_or_default())
            };
            let pair_checks: Rc<dyn Fn() -> Option<Rc<dyn KnowledgePairChecksPort>>> = {
                let this = this.clone();
                Rc::new(move || this.upgrade().and_then(|search| search.linking.borrow().ports.pair_checks.clone()))
            };
            let pair_checks_revision: Rc<dyn Fn() -> i64> = {
                let this = this.clone();
                Rc::new(move || this.upgrade().map_or(0, |search| search.linking.borrow().revision.get()))
            };
            let similarity = KnowledgeSimilarity::new(KnowledgeSimilarityOptions {
                store: store.clone(),
                graph: graph.clone(),
                index: index.clone(),
                summary: summary.clone(),
                body: {
                    let this = this.clone();
                    Rc::new(move |id| this.upgrade().and_then(|search| search.bodies.borrow().get(id).cloned()))
                },
                naming: Some({
                    let this = this.clone();
                    Rc::new(move |phrase| this.upgrade().map(|search| search.entries_naming(phrase)).unwrap_or_default())
                }),
                pair_checks: Some(pair_checks.clone()),
                pair_checks_revision: Some(pair_checks_revision.clone()),
                now: None,
            });
            let insights = KnowledgeInsights::new(KnowledgeInsightsOptions {
                store: store.clone(),
                graph: graph.clone(),
                similarity: similarity.clone(),
                index,
                summary,
                pair_checks: Some(pair_checks),
                pair_checks_revision: Some(pair_checks_revision),
                link_gap_queued: Some({
                    let this = this.clone();
                    Rc::new(move |a, b| {
                        let queued = this.upgrade().and_then(|search| search.linking.borrow().ports.link_gap_queued.clone());
                        queued.is_some_and(|queued| queued(a, b))
                    })
                }),
                stating: Some({
                    let this = this.clone();
                    Rc::new(move |claim| this.upgrade().map(|search| search.entries_stating(claim)).unwrap_or_default())
                }),
            });
            Self {
                store,
                graph,
                logger,
                bodies: RefCell::default(),
                openings: RefCell::default(),
                bm25: RefCell::default(),
                vectors,
                ready: RefCell::default(),
                text_chain: RefCell::new(Promise::resolved(())),
                unsubscribers: RefCell::default(),
                indexing: RefCell::default(),
                similarity,
                insights,
                linking: RefCell::default(),
                concept_summaries: RefCell::default(),
                concept_families: RefCell::default(),
                this: this.clone(),
            }
        })
    }

    /// Connects linking's side of the phase 2 cross-graph views (spec "Shared seams"): its LLM pair checks (contradictions in similar entries, the
    /// similarity graph and insights) and whether the re-linker has queued both entries of a link gap (insights' `queued`). Until called, there are no
    /// pair checks and no gap is queued. Calling again replaces both; [`Self::stop`] disconnects.
    pub fn connect_linking(&self, ports: KnowledgeLinkingConnection) {
        let previous = self.linking.borrow().clone();
        let subscription = previous.unsubscribe.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
        let pair_checks = ports.pair_checks.clone();
        let connected = Rc::new(LinkingPorts { ports, revision: Cell::new(previous.revision.get() + 1), unsubscribe: RefCell::default() });
        self.linking.replace(connected.clone());
        drop(previous);
        if let Some(pair_checks) = pair_checks {
            let moved = Rc::downgrade(&connected);
            let subscription = pair_checks.on_change(Rc::new(move || {
                if let Some(connected) = moved.upgrade() {
                    connected.revision.set(connected.revision.get() + 1);
                }
            }));
            connected.unsubscribe.replace(Some(subscription));
        }
    }
    /// Where concept details read their summaries from (`None`: none).
    pub fn connect_concept_summaries(&self, port: Option<Rc<dyn KnowledgeConceptSummariesPort>>) {
        let previous = self.concept_summaries.replace(port);
        drop(previous);
    }
    /// Where concept details read their families from (`concept_family_summaries.rs`; `None`: none).
    pub fn connect_concept_families(&self, port: Option<Rc<dyn KnowledgeConceptFamilySummariesPort>>) {
        let previous = self.concept_families.replace(port);
        drop(previous);
    }

    /// Subscribe to the store and index every entry's text (in the background, from now; queries wait for it). The same promise on every call.
    pub fn start(&self) -> Promise<()> {
        if let Some(ready) = &*self.ready.borrow() {
            return ready.clone();
        }
        let Some(this) = self.this.upgrade() else { return Promise::resolved(()) };
        let weak = self.this.clone();
        let subscription = self.store.on_change(Rc::new(move |change| {
            if let Some(this) = weak.upgrade() {
                this.on_store_change(change);
            }
        }));
        self.unsubscribers.borrow_mut().push(subscription);
        self.vectors.start();
        let ready = rt::spawn(async move { this.load_all().await });
        self.ready.replace(Some(ready.clone()));
        ready
    }
    /// Unsubscribes, disconnects linking, and waits for what is running to finish.
    pub async fn stop(&self) {
        for unsubscribe in self.unsubscribers.take() {
            unsubscribe.off();
        }
        self.connect_linking(KnowledgeLinkingConnection::default());
        self.similarity.idle().await;
        // The store changes just before queue their indexing first (`after_changes`).
        rt::promise::after_microtasks(1).await;
        let vectors = self.vectors.clone();
        let stopping = rt::spawn(async move { vectors.stop().await });
        let ready = self.ready.borrow().clone();
        if let Some(ready) = ready {
            ready.await;
        }
        let chain = self.text_chain.borrow().clone();
        chain.await;
        stopping.await;
    }

    /// The entries among `ids` whose title or body `holds` says so of.
    fn entries_whose_text(&self, ids: Vec<String>, holds: impl Fn(&str) -> bool) -> Vec<String> {
        let text = |id: &String| {
            let meta = self.store.get_meta(id)?;
            Some(format!("{}\n{}", meta.title, self.body_of(id)))
        };
        ids.into_iter().filter(|id| text(id).is_some_and(|text| holds(&text))).collect()
    }
    /// An entry's body as indexed; empty when unknown.
    fn body_of(&self, id: &str) -> Rc<str> {
        self.bodies.borrow().get(id).cloned().unwrap_or_else(|| "".into())
    }
    /// A body's opening lines, cut once per body: lists and insights show up to a few hundred of them at a time.
    fn opening_of(&self, id: &str) -> String {
        self.openings.borrow_mut().entry(id.to_owned()).or_insert_with(|| best_snippet(&self.body_of(id), &[], None, None)).clone()
    }
    /// Entries whose title or body names `phrase` (`names_phrase`), read through the keyword index; unscoped.
    pub fn entries_naming(&self, phrase: &str) -> Vec<String> {
        let ids = self.bm25.borrow().keys_with_all(&tokenize(phrase));
        if ids.is_empty() {
            return ids;
        }
        let Ok(pattern) = PhrasePattern::new(phrase) else { return Vec::new() };
        self.entries_whose_text(ids, |text| pattern.is_in(text))
    }
    /// Entries whose title or body states a claim's figure (`states_claim_number`), read through the keyword index; unscoped.
    pub fn entries_stating(&self, claim: &str) -> Vec<String> {
        let figure = claim_figure(claim);
        if figure.numbers.is_empty() {
            return Vec::new();
        }
        let terms: Vec<String> = figure.numbers.iter().flat_map(|n| tokenize(n)).collect();
        let ids = self.bm25.borrow().keys_with_all(&terms);
        if ids.is_empty() {
            return ids;
        }
        let Ok(pattern) = FigurePattern::new(figure) else { return Vec::new() };
        self.entries_whose_text(ids, |text| pattern.is_in(text))
    }
    /// The vector index search, similarity and facets share (retrieval spec, "The vector index port").
    pub fn vector_index(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.vectors.clone()
    }
    /// Index these entries now: text at once, embeddings first in the queue. Resolves when they are searchable by text and — within the vector index's
    /// bounded save wait — by meaning; the rest is embedded in the background. Starts at once, and runs on when the promise is dropped.
    ///
    /// A call for the same entries at the same version as one still in flight shares it: a save's route and the store's change listener both ask for
    /// the entries it added.
    pub fn index_entries(&self, ids: &[String]) -> Promise<Result<()>> {
        let version = |id: &String| {
            let meta = self.store.get_meta(id);
            let (hash, at) = meta.as_deref().map_or(("", ""), |meta| (&meta.content_hash, &meta.updated_at));
            format!("{id}:{hash}:{at}")
        };
        let key = ids.iter().map(version).collect::<Vec<_>>().join(",");
        if let Some(running) = self.indexing.borrow().get(&key) {
            return running.clone();
        }
        let Some(this) = self.this.upgrade() else { return Promise::resolved(Ok(())) };
        let done: Deferred<Result<()>> = Deferred::new();
        let run = done.promise();
        self.indexing.borrow_mut().insert(key.clone(), run.clone());
        let ids = ids.to_vec();
        rt::spawn(async move {
            let ready = this.when_ready();
            rt::promise::after_microtasks(1).await;
            ready.await;
            let indexed = this.index_entries_now(ids).await;
            let mut indexing = this.indexing.borrow_mut();
            if indexing.get(&key).is_some_and(|running| running.ptr_eq(&done.promise())) {
                indexing.remove(&key);
            }
            drop(indexing);
            done.resolve(indexed);
        })
        .detach();
        run
    }
    async fn index_entries_now(self: &Rc<Self>, ids: Vec<String>) -> Result<()> {
        let (this, texts) = (self.clone(), ids.clone());
        let indexed: Promise<Result<()>> = self.serialize_text(async move {
            for id in &texts {
                this.index_text(id).await?;
            }
            Ok(())
        });
        indexed.await?;
        self.vectors.embed_for_save(&ids).await;
        Ok(())
    }
    /// Resolves once the entries are loaded and their vectors attached or embedded (linking waits on it).
    pub async fn vectors_idle(&self) {
        self.after_changes().await;
        self.vectors.idle().await;
        // What waits for this is told a microtask later, idle already or not: linking's look after a start is counted from here.
        rt::promise::after_microtasks(1).await;
    }
    /// Resolves once queued text indexing and embedding have finished (tests, shutdown).
    pub async fn idle(&self) {
        self.after_changes().await;
        let chain = self.text_chain.borrow().clone();
        chain.await;
        self.vectors.idle().await;
        self.similarity.idle().await;
    }

    // Search

    /// One page of hits. Fails with a `KnowledgeError`: `KNOWLEDGE_INVALID` for a bad request or a cursor of another search, `KNOWLEDGE_NOT_FOUND` for
    /// an example the caller cannot see, `KNOWLEDGE_UNKNOWN_COLLECTION`. What TS checks here of a value's type (a query that is text, a known `sort`)
    /// is in the request's type; a route that takes raw JSON checks it before.
    pub async fn search(&self, request: &KnowledgeSearchRequest, visibility: &KnowledgeVisibility) -> Result<KnowledgeSearchResponse> {
        // Validate
        let query = str16::trim(request.query.as_deref().unwrap_or_default());
        if str16::len(query) > KNOWLEDGE_QUERY_MAX {
            return Err(invalid(format!("The query is longer than {KNOWLEDGE_QUERY_MAX} characters.")));
        }
        let similar_to = example_ids(request.similar_to.as_deref(), "similarTo")?;
        let unlike = example_ids(request.unlike.as_deref(), "unlike")?;
        if query.is_empty() && similar_to.is_empty() {
            return Err(invalid("The query is empty: send a query, or entry ids in similarTo."));
        }
        let filter = parse_knowledge_filters(request.filters.as_ref())?;
        let sort = request.sort.unwrap_or(KnowledgeSearchSort::Relevance);
        let diverse = request.diverse != Some(false);
        let limit = clamp_limit(request.limit, KNOWLEDGE_SEARCH_DEFAULT_LIMIT, KNOWLEDGE_SEARCH_MAX_LIMIT);
        let cursor = request.cursor.as_deref().map(decode_search_cursor).transpose()?;
        // "unfiled" narrows to entries with no collection, for callers who see everything (as in the entries and graph routes).
        let narrow = request.collections.as_deref().filter(|refs| !refs.is_empty()).map(|refs| self.resolve_visible(refs, visibility, true)).transpose()?;
        self.when_ready().await;
        let collections = self.store.list_collections();
        let known: Vec<String> = collections.iter().map(|collection| collection.id.clone()).collect();
        let scope = knowledge_scope(visibility, known.iter().cloned(), narrow.as_deref());
        let searched = scope_collection_ids(&scope, &known);
        // Examples must be visible to the caller (the narrowing does not hide them); a hidden one is refused like an unknown one.
        let visible_scope = if narrow.is_some() { knowledge_scope(visibility, known.iter().cloned(), None) } else { scope.clone() };
        for id in similar_to.iter().chain(&unlike) {
            if !self.store.get_meta(id).is_some_and(|meta| entry_in_scope(&meta, &visible_scope)) {
                return Err(KnowledgeError::new(KnowledgeErrorCode::NotFound, format!("No visible entry \"{}\".", str16::slice(id, 0, 80))).into());
            }
        }
        let fingerprint = search_fingerprint(query, narrow.as_deref(), &filter, &similar_to, &unlike, sort, diverse, visibility);
        if cursor.as_ref().is_some_and(|cursor| cursor.fingerprint != fingerprint) {
            return Err(invalid("The cursor belongs to another search: send the same request with it, or drop the cursor."));
        }

        // One predicate for visibility, filters and the examples
        let accepted: RefCell<HashMap<String, bool>> = RefCell::default();
        let accept = |id: &str| -> bool {
            if let Some(ok) = accepted.borrow().get(id) {
                return *ok;
            }
            let excluded = similar_to.iter().chain(&unlike).any(|example| example == id);
            let meta = if excluded { None } else { self.store.get_meta(id) };
            let ok = meta.is_some_and(|meta| entry_in_scope(&meta, &scope) && entry_matches_filter(&meta, &filter));
            accepted.borrow_mut().insert(id.to_owned(), ok);
            ok
        };

        // Signals
        self.vectors.backfill();
        let thresholds = self.vectors.thresholds();
        // "How long …" asks for a duration ("how long to warm up a new TikTok account"): "long" is the question, not a word to match ("as long as"); a
        // duration is said in hours, days or weeks, which the keyword signal searches beside the query's words.
        let duration = re!(r"\bhow\s+long\b", "i").test(query);
        // "How many …" asks for a count ("how many TikTok accounts per phone"): "many" (or "much") is the question, a stated number the answer.
        let count = !duration && re!(r"\bhow\s+(?:many|much)\b", "i").test(query);
        let shape = if duration {
            Some(AnswerShape::Duration)
        } else if count {
            Some(AnswerShape::Count)
        } else {
            None
        };
        let question = |token: &String| (duration && token == "long") || (count && (token == "many" || token == "much"));
        let terms: Vec<String> = tokenize(query).into_iter().filter(|token| !question(token)).collect();
        // Each word with its forms and synonyms in the entries ("warm" / "warming", "phone" / "iphone").
        let groups = self.term_groups(&terms);
        let keyword: Vec<String> = if query.is_empty() {
            Vec::new()
        } else {
            let mut wanted = groups.clone();
            if duration {
                wanted.extend(DURATION_TERMS.iter().cloned());
            }
            self.bm25.borrow().search(&wanted, &accept, CANDIDATES).into_iter().map(|hit| hit.key).collect()
        };
        let meaning_hits = if query.is_empty() { Vec::new() } else { self.meaning_search(query, &accept).await? };
        let meaning: Vec<String> = meaning_hits.iter().map(|hit| hit.entry_id.clone()).collect();
        let (similar, similar_hits) = if similar_to.is_empty() { Default::default() } else { self.example_search(&similar_to, &unlike, &accept) };

        // One hop through visible concepts: the best concepts, and the concepts of the best entries.
        let concept_matches = if query.is_empty() { Vec::new() } else { self.graph.search_concepts(&terms, &scope, CANDIDATES) };
        let mut expansion_seeds: HashMap<String, Vec<String>> = HashMap::new();
        let mut expansion: Vec<String> = Vec::new();
        if !query.is_empty() {
            let preliminary = fuse(&[(&keyword, WEIGHT_KEYWORD), (&meaning, WEIGHT_MEANING), (&similar, WEIGHT_SIMILAR)]);
            let mut seeds: IndexSet<String> = concept_matches.iter().take(5).map(|hit| hit.id.clone()).collect();
            for entry_id in preliminary.keys().take(3) {
                seeds.extend(self.graph.concept_ids_of_entry(entry_id).iter().cloned());
            }
            let mut scores: IndexMap<String, f64> = IndexMap::new();
            for (rank, concept_id) in seeds.iter().enumerate() {
                for entry_id in self.graph.visible_entries_of(concept_id, &scope) {
                    if !accept(&entry_id) {
                        continue;
                    }
                    let via = expansion_seeds.entry(entry_id.clone()).or_default();
                    if via.len() < MATCH_CONCEPTS {
                        via.push(concept_id.clone());
                    }
                    *scores.entry(entry_id).or_default() += 1.0 / (1 + rank) as f64;
                }
            }
            expansion = best_first(scores).into_iter().take(CANDIDATES).map(|(id, _)| id).collect();
        }

        // Fuse, sort, diversify
        let entry_scores =
            fuse(&[(&keyword, WEIGHT_KEYWORD), (&meaning, WEIGHT_MEANING), (&similar, WEIGHT_SIMILAR), (&expansion, WEIGHT_EXPANSION)]);
        // The best possible entry score (first in every list that ran), so scores land in 0..1.
        let from_query = if query.is_empty() { 0.0 } else { WEIGHT_KEYWORD + WEIGHT_MEANING + WEIGHT_EXPANSION };
        let from_examples = if similar_to.is_empty() { 0.0 } else { WEIGHT_SIMILAR };
        let scale = (from_query + from_examples) / (RRF_K + 1.0);
        let normalized = |score: f64| (num::round((score / scale) * 1e4) / 1e4).min(1.0);
        let ranked = if sort == KnowledgeSearchSort::Newest {
            self.rank(&entry_scores, sort, diverse, &[], None)
        } else {
            self.with_other_sides(self.rank(&entry_scores, sort, diverse, &terms, duration.then_some(&groups)), &scope, &groups)
        };

        // Concept hits (first page only)
        // A concept is one ranked list, an entry the sum of up to four: their fused scores are not on one scale, and a concept would never outrank an
        // entry found by two signals (the top concept fuses to 1/61, the top entry to up to 2.5/61). A concept hit's score is its own list's,
        // normalized like an entry's (1 for the first), times the share of the query its name or aliases hold: the concept named like the query scores
        // near 1 and is listed among the best entries; one matched in its description only scores 0 and comes after them. The best scores are listed.
        let max_concepts = (limit / 3).max(1);
        let mut concept_items: Vec<ConceptItem> = Vec::new();
        if cursor.is_none() {
            let concept_scale = WEIGHT_CONCEPT / (RRF_K + 1.0);
            let score = |rank: usize, named: f64| num::round((WEIGHT_CONCEPT / (RRF_K + rank as f64 + 1.0) / concept_scale) * named * 1e4) / 1e4;
            let mut scored: Vec<(&str, f64)> = concept_matches.iter().enumerate().map(|(rank, hit)| (hit.id.as_str(), score(rank, hit.named))).collect();
            sort::sort_by(&mut scored, |a, b| highest(a.1, b.1));
            for (id, score) in scored {
                if concept_items.len() >= max_concepts {
                    break;
                }
                let behind = self.graph.visible_entries_of(id, &scope).into_iter().filter(|entry_id| accept(entry_id));
                let mut entries: Vec<(String, f64, String)> = behind
                    .map(|entry_id| {
                        let saved_at = self.store.get_meta(&entry_id).map(|meta| meta.saved_at.clone()).unwrap_or_default();
                        let score = entry_scores.get(&entry_id).copied().unwrap_or(0.0);
                        (entry_id, score, saved_at)
                    })
                    .collect();
                sort::sort_by(&mut entries, |a, b| {
                    highest(a.1, b.1).then_with(|| intl::locale_compare(&b.2, &a.2)).then_with(|| str16::compare(&a.0, &b.0))
                });
                entries.truncate(3);
                // With filters, a concept whose visible entries all fail them is not a hit.
                if !entries.is_empty() && self.graph.concept_ref(id, &scope).is_some() {
                    concept_items.push(ConceptItem { id: id.to_owned(), score, entry_ids: entries.into_iter().map(|(id, _, _)| id).collect() });
                }
            }
        }

        // Page
        let signals = Signals {
            words: query_words(query).into_iter().filter(|word| !word.tokens.iter().all(question)).collect(),
            groups,
            keyword: keyword.into_iter().collect(),
            meaning: meaning_hits.into_iter().map(|hit| (hit.entry_id.clone(), hit)).collect(),
            similar: similar_hits.into_iter().map(|hit| (hit.entry_id.clone(), hit)).collect(),
            similar_ids: similar.into_iter().collect(),
            expansion: expansion.into_iter().collect(),
            expansion_seeds,
            thresholds,
            shape,
        };
        let mut hits: Vec<KnowledgeSearchHit> = Vec::new();
        let mut next = cursor.as_ref().map_or(0, |cursor| cursor.offset);
        let mut concepts = concept_items.into_iter().peekable();
        while hits.len() < limit && (next < ranked.len() || concepts.peek().is_some()) {
            let entry = ranked.get(next);
            if let Some(concept) = concepts.next_if(|concept| entry.is_none_or(|entry| concept.score > normalized(entry.fused))) {
                let Some(found) = self.graph.concept_ref(&concept.id, &scope) else { continue };
                let titled = |id: &String| KnowledgeEntryTitle {
                    id: id.clone(),
                    title: self.store.get_meta(id).map_or_else(|| id.clone(), |meta| meta.title.clone()),
                };
                hits.push(KnowledgeSearchHit::Concept(KnowledgeConceptHit {
                    score: concept.score,
                    concept: KnowledgeHitConcept { concept_ref: found.concept_ref, description: found.description },
                    entries: Some(concept.entry_ids.iter().map(titled).collect()),
                    entry_ids: concept.entry_ids,
                }));
                continue;
            }
            next += 1;
            let Some(entry) = entry else { continue };
            let Some(meta) = self.store.get_meta(&entry.id) else { continue };
            hits.push(KnowledgeSearchHit::Entry(self.entry_hit(&meta, &scope, normalized(entry.fused), &signals)));
        }
        let facets = (request.facets == Some(true)).then(|| {
            let metas: Vec<Rc<KnowledgeEntryMeta>> = ranked.iter().filter_map(|item| self.store.get_meta(&item.id)).collect();
            compute_knowledge_facets(&metas, &scope, &collections)
        });
        Ok(KnowledgeSearchResponse {
            hits,
            searched,
            total: Some(ranked.len() as i64),
            next_cursor: Some((next < ranked.len()).then(|| encode_search_cursor(next, &fingerprint))),
            facets,
        })
    }

    async fn meaning_search(&self, query: &str, accept: &dyn Fn(&str) -> bool) -> Result<Vec<KnowledgeVectorHit>> {
        let vector = self.vectors.embed_query(query).await?;
        Ok(vector.map(|vector| self.vectors.search(&vector, accept, CANDIDATES, None)).unwrap_or_default())
    }

    /// Query by example: the entries nearest mean(similar_to) of the examples' entry vectors (at or above the model's `minimum`); with `unlike`, an
    /// entry closer to mean(unlike) than to the examples drops by the difference. BM25 over the examples' titles and openings when none has vectors.
    ///
    /// `unlike` steers the order, not the target: a sentence model puts every text in a narrow cone (multilingual-e5 scores any two entries 0.73–0.99),
    /// so subtracting a vector removes much of what all entries share and would leave nothing above `minimum`. Both similarities are rescaled from
    /// [minimum, 1] to [0, 1] first, which spreads that narrow band out. Only the excess counts, so entries on the examples' topic that merely share it
    /// with the unlike entry keep their place.
    fn example_search(&self, similar_to: &[String], unlike: &[String], accept: &dyn Fn(&str) -> bool) -> (Vec<String>, Vec<KnowledgeVectorHit>) {
        let vectors_of = |ids: &[String]| ids.iter().filter_map(|id| self.vectors.entry_vector(id)).collect::<Vec<_>>();
        let ids_of = |hits: &[KnowledgeVectorHit]| hits.iter().map(|hit| hit.entry_id.clone()).collect();
        if let Some(target) = normalized_mean(&vectors_of(similar_to)) {
            let Some((away, thresholds)) = normalized_mean(&vectors_of(unlike)).zip(self.vectors.thresholds()) else {
                let hits = self.vectors.search(&target, accept, CANDIDATES, None);
                return (ids_of(&hits), hits);
            };
            let floor = thresholds.minimum;
            let spread = |similarity: f64| ((similarity - floor) / (1.0 - floor).max(1e-6)).max(0.0);
            let steer = |hit: KnowledgeVectorHit| {
                let away_similarity = self.vectors.entry_vector(&hit.entry_id).map_or(floor, |vector| dot_of(&vector, &away));
                let near = spread(hit.score);
                let order = near - (spread(away_similarity) - near).max(0.0);
                (hit, order)
            };
            let mut steered: Vec<(KnowledgeVectorHit, f64)> =
                self.vectors.search(&target, accept, KNOWLEDGE_SEARCH_MAX_RESULTS, None).into_iter().map(steer).collect();
            sort::sort_by(&mut steered, |a, b| {
                highest(a.1, b.1).then_with(|| highest(a.0.score, b.0.score)).then_with(|| str16::compare(&a.0.entry_id, &b.0.entry_id))
            });
            steered.truncate(CANDIDATES);
            let hits: Vec<KnowledgeVectorHit> = steered.into_iter().map(|(hit, _)| hit).collect();
            return (ids_of(&hits), hits);
        }
        let mut terms: Vec<Vec<String>> = Vec::new();
        for id in similar_to {
            let title = self.store.get_meta(id).map(|meta| tokenize(&meta.title)).unwrap_or_default();
            terms.extend(title.into_iter().chain(tokenize(&first_words(&self.body_of(id), EXAMPLE_WORDS))).map(|term| vec![term]));
        }
        let found = self.bm25.borrow().search(&terms, accept, CANDIDATES);
        (found.into_iter().map(|hit| hit.key).collect(), Vec::new())
    }

    /// Both sides of a disagreement the query finds: each of the first [`OTHER_SIDE_WINDOW`] hits (by its own place, whether or not another hit brought
    /// it up) that an LLM pair check found to contradict an entry further down (within [`OTHER_SIDE_REACH`] places: the query found it too), with a note
    /// about the query ([`OTHER_SIDE_NOTED`] of its words by idf), brings it up to just after itself, at most [`OTHER_SIDE_MAX`] of them: those whose
    /// note is most about the query first (its query words, by their BM25 idf), then those that would otherwise fall past the window, then the higher
    /// placed. A side brought up from past the window brings no other. The same results always come in the same order, so pages stay stable.
    ///
    /// Before, a hit another hit brought up brought none of its own, and a hit already placed was skipped: on the live base "VPN or proxy for a US TikTok
    /// account" placed jason first, who brought up daniel (#2) and Alex (#3), so neither brought up Ema's NordVPN post (daniel's checked disagreement, #9)
    /// or Ema's "VPN matters less" (Alex's, #7).
    fn with_other_sides(&self, ranked: Vec<Ranked>, scope: &KnowledgeScope, groups: &[Vec<String>]) -> Vec<Ranked> {
        let checks = self.linking.borrow().ports.pair_checks.clone();
        let Some(checks) = checks.filter(|_| ranked.len() >= 2) else { return ranked };
        let place: HashMap<&str, usize> = ranked.iter().take(OTHER_SIDE_REACH).enumerate().map(|(at, item)| (item.id.as_str(), at)).collect();
        let found = find_contradictions(FindContradictionsOptions {
            graph: &*self.graph,
            scope,
            pair_checks: Some(&*checks),
            accept: &|id| place.contains_key(id),
            entry_id: None,
            entry_meta: Some(&|id| self.store.get_meta(id)),
        });
        let bm25 = self.bm25.borrow();
        // A query word counts once, by its own idf, whichever of its forms or synonyms a note holds.
        let idf = |group: &Vec<String>| group.first().map_or(0.0, |word| bm25.idf(word));
        let whole = groups.iter().fold(0.0, |sum, group| sum + idf(group));
        let mut sides: HashMap<String, Vec<OtherSide>> = HashMap::new();
        for item in found.into_values() {
            let Some(note) = item.note.filter(|_| item.source == orq_api_5::api_pkg::KnowledgeContradictionSource::Checked) else { continue };
            // How much of the query the note is about: its query words, rare ones weighing more. A disagreement about the query holds at least half of
            // it ([`OTHER_SIDE_NOTED`]); one whose note holds only the words every result has ("TikTok account") is about something else (daniel's VPN
            // disagreements, for "how long to warm up a new TikTok account"): its other side stays where the query put it.
            let said: HashSet<String> = tokenize(&note).into_iter().collect();
            let noted = groups.iter().fold(0.0, |sum, group| sum + if group.iter().any(|token| said.contains(token)) { idf(group) } else { 0.0 });
            if noted <= 0.0 || noted < OTHER_SIDE_NOTED * whole {
                continue;
            }
            for (x, y) in [(&item.a, &item.b), (&item.b, &item.a)] {
                let Some(at) = place.get(y.as_str()) else { continue };
                sides.entry(x.clone()).or_default().push(OtherSide { id: y.clone(), at: *at, noted });
            }
        }
        if sides.is_empty() {
            return ranked;
        }
        let mut order: IndexSet<&str> = IndexSet::new();
        for item in &ranked {
            // Depth first: a side brought up brings up its own at once, before the next one of the hit that brought it.
            let mut emitting = vec![vec![item.id.as_str()].into_iter()];
            while let Some(siblings) = emitting.last_mut() {
                let Some(id) = siblings.next() else {
                    emitting.pop();
                    continue;
                };
                if !order.insert(id) {
                    continue;
                }
                let Some(at) = place.get(id).copied().filter(|at| *at < OTHER_SIDE_WINDOW) else { continue };
                let mut others: Vec<&OtherSide> =
                    sides.get(id).into_iter().flatten().filter(|side| !order.contains(side.id.as_str()) && side.at > at).collect();
                sort::sort_by(&mut others, |x, y| {
                    let past = |side: &OtherSide| side.at < OTHER_SIDE_WINDOW;
                    highest(x.noted, y.noted).then_with(|| past(x).cmp(&past(y))).then_with(|| x.at.cmp(&y.at))
                });
                others.truncate(OTHER_SIDE_MAX);
                emitting.push(others.into_iter().map(|side| side.id.as_str()).collect::<Vec<_>>().into_iter());
            }
        }
        let by_id: HashMap<&str, &Ranked> = ranked.iter().map(|item| (item.id.as_str(), item)).collect();
        order.iter().filter_map(|id| by_id.get(id).map(|item| (*item).clone())).collect()
    }
    /// Each query token with the forms of it the entries hold ("warm" / "warming" / "warmed", "use" / "using") and its synonyms there (`QUERY_SYNONYMS`);
    /// the token itself first. A group matches as one word: BM25 scores the best of its terms, a passage holds it once.
    pub fn term_groups(&self, terms: &[String]) -> Vec<Vec<String>> {
        let bm25 = self.bm25.borrow();
        let group_of = |term: &String| {
            let mut out: IndexSet<String> = IndexSet::from([term.clone()]);
            out.extend(term_forms(term).into_iter().filter(|form| bm25.has(form)));
            for group in QUERY_SYNONYMS.iter().filter(|group| group.contains(term)) {
                out.extend(group.iter().filter(|other| bm25.has(other)).cloned());
            }
            out.into_iter().collect()
        };
        terms.iter().collect::<IndexSet<_>>().into_iter().map(group_of).collect()
    }

    /// What a query asks about, of its word groups: those whose word is on at most [`SUBJECT_MAX_SHARE`] of the entries ("warm" in "how long to warm up a
    /// new TikTok account", not "tiktok" or "account"), else the rarest one.
    fn subject_of<'g>(&self, groups: &'g [Vec<String>]) -> Vec<&'g Vec<String>> {
        let bm25 = self.bm25.borrow();
        let word = |group: &'g Vec<String>| group.first().map_or("", String::as_str);
        let most = SUBJECT_MAX_SHARE * bm25.size() as f64;
        let rare: Vec<&Vec<String>> = groups.iter().filter(|group| bm25.document_frequency(word(group)) as f64 <= most).collect();
        if !rare.is_empty() {
            return rare;
        }
        groups.iter().reduce(|x, y| if bm25.idf(word(y)) > bm25.idf(word(x)) { y } else { x }).into_iter().collect()
    }

    /// Whether an entry states a duration in a clause (a sentence, a line, a part between semicolons) of its title or body that holds a word of the
    /// query's subject: "3-5 days of warming up", "warm it up for 48 hours", not "check account country after 60 days".
    fn answers_duration(&self, id: &str, subject: &[&Vec<String>]) -> bool {
        let title = self.store.get_meta(id).map(|meta| meta.title.clone()).unwrap_or_default();
        let text = format!("{title}\n{}", self.body_of(id));
        DURATION.match_all(&text).any(|found| {
            let clause: HashSet<String> = tokenize(clause_around(&text, found.start(), found.end())).into_iter().collect();
            subject.iter().any(|group| group.iter().any(|token| clause.contains(token)))
        })
    }

    /// The ranked entry list (≤ KNOWLEDGE_SEARCH_MAX_RESULTS): sorted, then spread apart by MMR. By relevance a survey ([`is_survey_entry`]) ranks at
    /// [`SURVEY_RANK`] of its score unless the query asks for one ([`SURVEY_QUERY_WORDS`]): it restates what the entries it surveys say, so it matches
    /// most queries on their topic, with a passage about something else. A query that asks how long (`duration_of`: its word groups) ranks an entry
    /// stating no duration beside its subject at [`NO_DURATION_RANK`] of its score.
    fn rank(
        &self,
        entry_scores: &IndexMap<String, f64>,
        sort: KnowledgeSearchSort,
        diverse: bool,
        terms: &[String],
        duration_of: Option<&Vec<Vec<String>>>,
    ) -> Vec<Ranked> {
        if sort == KnowledgeSearchSort::Newest {
            let dated = |(id, fused): (&String, &f64)| Some((self.store.get_meta(id)?, Ranked { id: id.clone(), fused: *fused, rank: *fused }));
            let mut dated: Vec<(Rc<KnowledgeEntryMeta>, Ranked)> = entry_scores.iter().filter_map(dated).collect();
            sort::sort_by(&mut dated, |a, b| newest_first((&a.0.saved_at, &a.1.id), (&b.0.saved_at, &b.1.id)));
            dated.truncate(KNOWLEDGE_SEARCH_MAX_RESULTS);
            return dated.into_iter().map(|(_, item)| item).collect();
        }
        let now = rt::time::now_ms() as f64;
        let mut ranked: Vec<Ranked> = Vec::new();
        let surveys_wanted = terms.iter().any(|term| SURVEY_QUERY_WORDS.contains(term));
        let subject = duration_of.map(|groups| self.subject_of(groups)).unwrap_or_default();
        for (id, fused) in entry_scores {
            let meta = self.store.get_meta(id);
            let survey = !surveys_wanted && meta.as_ref().is_some_and(|meta| is_survey_entry(&meta.kind, &meta.title));
            let recency = match (sort, &meta) {
                (KnowledgeSearchSort::Recent, None) => continue,
                (KnowledgeSearchSort::Recent, Some(meta)) => recency_factor(meta, now),
                _ => 1.0,
            };
            let survey_rank = if survey { SURVEY_RANK } else { 1.0 };
            let duration_rank = if !subject.is_empty() && !self.answers_duration(id, &subject) { NO_DURATION_RANK } else { 1.0 };
            ranked.push(Ranked { id: id.clone(), fused: *fused, rank: fused * recency * (survey_rank * duration_rank) });
        }
        sort::sort_by(&mut ranked, |a, b| highest(a.rank, b.rank).then_with(|| str16::compare(&a.id, &b.id)));
        ranked.truncate(KNOWLEDGE_SEARCH_MAX_RESULTS);
        if diverse { mmr(ranked, |id| self.vectors.entry_vector(id)) } else { ranked }
    }

    fn entry_hit(&self, meta: &KnowledgeEntryMeta, scope: &KnowledgeScope, score: f64, signals: &Signals) -> KnowledgeEntryHit {
        let id = meta.id.as_str();
        let meaning_hit = signals.meaning.get(id);
        let similar_hit = signals.similar.get(id);
        let via: Vec<KnowledgeMatchSignal> = [
            (signals.keyword.contains(id), KnowledgeMatchSignal::Keyword),
            (meaning_hit.is_some(), KnowledgeMatchSignal::Meaning),
            (signals.similar_ids.contains(id), KnowledgeMatchSignal::Similar),
            (signals.expansion.contains(id), KnowledgeMatchSignal::Concept),
        ]
        .into_iter()
        .filter(|(found, _)| *found)
        .map(|(_, signal)| signal)
        .collect();
        let (terms, coverage) = {
            let bm25 = self.bm25.borrow();
            let holds = |group: &[String]| group.iter().any(|token| bm25.contains(id, token));
            let group_of = |token: &String| signals.groups.iter().rfind(|group| group.first() == Some(token));
            let held = |token: &String| holds(group_of(token).map_or(std::slice::from_ref(token), Vec::as_slice));
            let terms: Vec<String> = signals.words.iter().filter(|word| word.tokens.iter().all(held)).map(|word| word.word.clone()).collect();
            let groups = &signals.groups;
            let coverage = if groups.is_empty() { 0.0 } else { groups.iter().filter(|group| holds(group)).count() as f64 / groups.len() as f64 };
            (terms, coverage)
        };
        let similarity = meaning_hit.into_iter().chain(similar_hit).map(|hit| hit.score).reduce(f64::max).filter(|similarity| similarity.is_finite());
        let body = self.body_of(id);
        let passage = meaning_hit.map(|hit| (query_passage(hit, &body, &signals.groups, signals.shape), hit.chunks));
        let seeds = signals.expansion_seeds.get(id).map(Vec::as_slice).unwrap_or_default();
        let found = KnowledgeEntryMatch {
            band: match_band(similarity, coverage, &via, signals.thresholds),
            via,
            terms,
            passage: passage.map(|((chunk, span), chunks)| KnowledgeMatchPassage {
                start: span.start as i64,
                end: span.end as i64,
                chunk: chunk as i64,
                chunks: chunks as i64,
            }),
            concepts: seeds.iter().filter_map(|concept_id| self.graph.concept_ref(concept_id, scope)).map(|found| found.concept_ref).collect(),
        };
        let span = passage.map(|((_, span), _)| span).or_else(|| similar_hit.map(|hit| hit.span));
        let snippet = best_snippet(&body, &signals.groups, span, signals.shape);
        KnowledgeEntryHit { score, entry: self.summary(meta, scope, Some(snippet)), r#match: Some(found) }
    }

    // Read views

    /// The scope of a request, given its (already resolved) narrowing.
    pub fn scope(&self, visibility: &KnowledgeVisibility, narrow: Option<&[String]>) -> KnowledgeScope {
        knowledge_scope(visibility, self.store.list_collections().into_iter().map(|collection| collection.id), narrow)
    }
    /// An entry as the read views show it; `snippet`: its opening when `None`.
    pub fn summary(&self, meta: &KnowledgeEntryMeta, scope: &KnowledgeScope, snippet: Option<String>) -> KnowledgeEntrySummary {
        KnowledgeEntrySummary {
            meta: KnowledgeEntryMeta { collections: visible_collections(meta, scope), ..meta.clone() },
            snippet: snippet.unwrap_or_else(|| self.opening_of(&meta.id)),
            link_count: self.graph.link_count(&meta.id) as i64,
            citation: knowledge_citation(meta),
        }
    }
    /// Newest first; `collection` is an id, `unfiled`, or `None`. The filter params (comma-separated lists, ISO bounds) mean what they mean in search.
    pub async fn list_entries(&self, query: &KnowledgeEntriesQuery, visibility: &KnowledgeVisibility) -> Result<KnowledgeEntriesResponse> {
        let filter = parse_knowledge_filters(Some(&KnowledgeSearchFilters {
            kinds: split_filter_list(query.kinds.as_deref(), Some("kinds"))?,
            authors: split_filter_list(query.authors.as_deref(), Some("authors"))?,
            years: split_filter_list(query.years.as_deref(), Some("years"))?,
            posted_after: query.posted_after.clone(),
            posted_before: query.posted_before.clone(),
            saved_after: query.saved_after.clone(),
            saved_before: query.saved_before.clone(),
        }))?;
        self.when_ready().await;
        let limit = clamp_limit(query.limit, KNOWLEDGE_ENTRIES_DEFAULT_LIMIT, KNOWLEDGE_ENTRIES_MAX_LIMIT);
        let collection = json::non_empty(query.collection.as_deref());
        let narrow = collection.map(|collection| self.resolve_visible(&[collection.to_owned()], visibility, true)).transpose()?;
        let scope = self.scope(visibility, narrow.as_deref());
        let after = json::non_empty(query.cursor.as_deref()).map(decode_cursor).transpose()?;
        let all = self.store.list_meta();
        // The cursor is independent of ordering: earlier pages are discarded before the remaining entries are sorted.
        let later = |meta: &KnowledgeEntryMeta| {
            after.as_ref().is_none_or(|(saved_at, id)| newest_first((&meta.saved_at, &meta.id), (saved_at, id)) == Ordering::Greater)
        };
        let matching = |meta: &&Rc<KnowledgeEntryMeta>| entry_in_scope(meta, &scope) && entry_matches_filter(meta, &filter) && later(meta);
        let mut metas: Vec<&Rc<KnowledgeEntryMeta>> = all.iter().filter(matching).collect();
        sort::sort_by(&mut metas, |a, b| newest_meta(a, b));
        let more = metas.len() > limit;
        metas.truncate(limit);
        Ok(KnowledgeEntriesResponse {
            entries: metas.iter().map(|meta| self.summary(meta, &scope, None)).collect(),
            next_cursor: metas.last().filter(|_| more).map(|last| encode_cursor(last)),
        })
    }
    /// A visible entry with its concepts, related and similar entries and possible duplicates; `None` when hidden or unknown. With `even_if_hidden`, its
    /// collections, related and similar entries are still only the visible ones.
    pub async fn entry_detail(&self, id: &str, visibility: &KnowledgeVisibility, options: KnowledgeEntryDetailOptions) -> Result<Option<KnowledgeEntryDetail>> {
        self.when_ready().await;
        let scope = self.scope(visibility, None);
        let Some(meta) = self.store.get_meta(id).filter(|meta| options.even_if_hidden || entry_in_scope(meta, &scope)) else { return Ok(None) };
        let Some(mut entry) = self.store.get_entry(id).await? else { return Ok(None) };
        let related = self.graph.related_entries(id, &scope, RELATED_LIMIT).into_iter().filter_map(|related| self.store.get_meta(&related.id));
        let related = related.map(|meta| self.summary(&meta, &scope, None)).collect();
        let found = self.similarity.for_entry(id, &scope);
        let novelty = self.similarity.novelty(id, &scope);
        entry.meta.collections = visible_collections(&entry.meta, &scope);
        Ok(Some(KnowledgeEntryDetail {
            entry,
            concepts: self.graph.concepts_of_entry(id, &scope),
            related,
            similar: Some(found.similar),
            possible_duplicates: Some(found.possible_duplicates),
            novelty,
            disagreements_total: Some(found.disagreements_total).filter(|total| *total > found.disagreements.len() as i64),
            disagreements: Some(found.disagreements),
            citation: knowledge_citation(&*meta),
        }))
    }
    /// An entry (`ke_…`) or concept id; `None` when hidden or unknown. Its `graph_id` is `None`: the route names the graph.
    pub async fn item(&self, id: &str, visibility: &KnowledgeVisibility) -> Result<Option<KnowledgeItemResponse>> {
        let item = if is_knowledge_entry_id(id) {
            let entry = self.entry_detail(id, visibility, KnowledgeEntryDetailOptions::default()).await?;
            entry.map(|entry| KnowledgeItem::Entry { entry })
        } else {
            self.concept_detail(id, visibility).await.map(|concept| KnowledgeItem::Concept { concept })
        };
        Ok(item.map(|item| KnowledgeItemResponse { item, graph_id: None }))
    }
    /// A visible concept with its visible entries (a Person's own first, then newest first), neighbours, summary and family; `None` when hidden or
    /// unknown.
    pub async fn concept_detail(&self, id: &str, visibility: &KnowledgeVisibility) -> Option<KnowledgeConceptDetail> {
        self.when_ready().await;
        let scope = self.scope(visibility, None);
        let view = self.graph.concept(id, &scope)?;
        // Every visible entry behind it (a merged concept's: those of its visible sources), newest first; a Person's own entries (by author or handle)
        // before those that cite or discuss them.
        let mut newest: Vec<Rc<KnowledgeEntryMeta>> = view.entry_ids.iter().filter_map(|entry_id| self.store.get_meta(entry_id)).collect();
        sort::sort_by(&mut newest, |a, b| newest_meta(a, b));
        if let Some(authored) = self.graph.person_authorship(&view.concept.concept_ref.id) {
            let (own, others): (Vec<_>, Vec<_>) = newest.into_iter().partition(|meta| authored(meta));
            newest = own.into_iter().chain(others).collect();
        }
        // Served only to a caller who can see every entry it was written from (`concept_summaries.rs`).
        let visible = |entry_id: &str| self.store.get_meta(entry_id).filter(|meta| entry_in_scope(meta, &scope));
        let canonical = self.graph.canonical_concept_id(id);
        let summaries = self.concept_summaries.borrow().clone();
        let behind: IndexSet<String> = view.entry_ids.iter().cloned().collect();
        let summary = summaries.and_then(|summaries| summaries.summary_for(&canonical, ConceptSummaryCaller { visible: &visible, behind: &behind }));
        // Its visible family members; the name and summary as concept summaries (`concept_family_summaries.rs`).
        let families = self.concept_families.borrow().clone();
        let family = families.and_then(|families| {
            let caller = FamilyCaller {
                concept: &|concept_id| self.graph.concept_ref(concept_id, &scope).map(|found| found.concept_ref),
                visible: &visible,
                behind: &|concept_id| self.graph.visible_entries_of(concept_id, &scope),
            };
            families.family_for(&canonical, caller)
        });
        Some(KnowledgeConceptDetail {
            concept: view.concept,
            collections: view.collections,
            entries: newest.iter().take(CONCEPT_ENTRIES_LIMIT).map(|meta| self.summary(meta, &scope, None)).collect(),
            neighbors: view.neighbors,
            merged_from: Some(view.merged_from),
            similar_concepts: Some(view.similar_concepts),
            entry_ids: Some(newest.iter().take(CONCEPT_ENTRY_IDS_LIMIT).map(|meta| meta.id.clone()).collect()),
            summary,
            family,
        })
    }
    /// `collections` is the contract's comma-separated list of ids (or `unfiled`). Fails with `KNOWLEDGE_NOT_FOUND` when nothing visible has the id of
    /// `focus`.
    pub fn graph_view(&self, query: &KnowledgeGraphQuery, visibility: &KnowledgeVisibility) -> Result<KnowledgeGraphResponse> {
        let refs = query.collections.as_deref().unwrap_or_default().split(',').map(str16::trim).filter(|part| !part.is_empty());
        let refs: Vec<String> = refs.map(str::to_owned).collect();
        let narrow = if refs.is_empty() { None } else { Some(self.resolve_visible(&refs, visibility, true)?) };
        let scope = self.scope(visibility, narrow.as_deref());
        let options = KnowledgeGraphWalkOptions {
            focus: query.focus.clone(),
            depth: query.depth,
            limit: Some(query.limit.unwrap_or(KNOWLEDGE_GRAPH_MAX_NODES as i64)),
        };
        let nothing = || KnowledgeError::new(KnowledgeErrorCode::NotFound, "Nothing visible has that id.").into();
        self.graph.graph(&scope, options).ok_or_else(nothing)
    }
    /// Collection ids for refs (ids or exact names) the caller can see. A hidden collection is refused like an unknown one
    /// (`KNOWLEDGE_UNKNOWN_COLLECTION`), and the message lists only what the caller can see.
    pub fn resolve_visible(&self, refs: &[String], visibility: &KnowledgeVisibility, allow_unfiled: bool) -> Result<Vec<String>> {
        let sees = |id: &String| match visibility {
            KnowledgeVisibility::All => true,
            KnowledgeVisibility::Collections { ids } => ids.contains(id),
        };
        let mut out: Vec<String> = Vec::new();
        for reference in refs {
            let id = if allow_unfiled && str16::trim(reference).to_lowercase() == UNFILED {
                (*visibility == KnowledgeVisibility::All).then(|| UNFILED.to_owned())
            } else {
                self.store.resolve_collection(reference).map(|collection| collection.id).filter(|id| sees(id))
            };
            if let Some(id) = id {
                if !out.contains(&id) {
                    out.push(id);
                }
                continue;
            }
            let collections = self.store.list_collections();
            let names: Vec<String> = collections.iter().filter(|collection| sees(&collection.id)).map(|collection| format!("\"{}\"", collection.name)).collect();
            let listed = if names.is_empty() { "No collections are visible.".to_owned() } else { format!("Collections: {}.", names.join(", ")) };
            let message = format!("No collection \"{}\" here. {listed}", str16::slice(reference, 0, 80));
            return Err(KnowledgeError::new(KnowledgeErrorCode::UnknownCollection, message).into());
        }
        Ok(out)
    }

    // Indexing

    fn when_ready(&self) -> Promise<()> {
        self.start()
    }
    /// [`Self::when_ready`], once the store changes before this call have queued their indexing: they wait on the same promise, a microtask long.
    async fn after_changes(&self) {
        let ready = self.when_ready();
        rt::promise::after_microtasks(1).await;
        ready.await;
    }

    fn on_store_change(&self, change: &KnowledgeEntryChange) {
        // Visibility and filters read collections from the store live, and collections are not embedded.
        if change.kind == KnowledgeEntryChangeKind::Relabelled {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        if change.kind == KnowledgeEntryChangeKind::Deleted {
            let ids = change.entry_ids.clone();
            let ready = self.when_ready();
            rt::spawn(async move {
                rt::promise::after_microtasks(1).await;
                ready.await;
                let search = this.clone();
                let removed = this.serialize_text(async move {
                    for id in &ids {
                        search.remove_doc(id);
                    }
                    search.vectors.retain().await;
                });
                removed.await;
            })
            .detach();
            return;
        }
        let indexed = self.index_entries(&change.entry_ids);
        rt::spawn(async move {
            if let Err(error) = indexed.await {
                this.logger.warn(&format!("knowledge: indexing failed ({})", error.message()));
            }
        })
        .detach();
    }

    /// Runs `task` once the text indexing before it has finished, however it ended.
    fn serialize_text<T: Clone + 'static>(&self, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let before = self.text_chain.borrow().clone();
        let run = rt::spawn(async move {
            before.await;
            task.await
        });
        let ended = run.clone();
        let chain = rt::spawn(async move {
            ended.await;
        });
        self.text_chain.replace(chain);
        run
    }

    async fn load_all(self: &Rc<Self>) {
        let metas = self.store.list_meta();
        let workers = (0..LOAD_WORKERS.min(metas.len())).map(|worker| -> LocalBoxFuture<'static, ()> {
            let (this, metas) = (self.clone(), metas.clone());
            Box::pin(async move {
                for meta in metas.iter().skip(worker).step_by(LOAD_WORKERS) {
                    if let Err(error) = this.index_text(&meta.id).await {
                        this.logger.warn(&format!("knowledge: could not index entry {} ({})", meta.id, error.message()));
                    }
                }
            })
        });
        rt::promise::all_settled(workers).await;
        // Attach cached vectors now; the rest are embedded in the background (and again for each new model).
        self.vectors.backfill_all().await;
    }

    async fn index_text(&self, id: &str) -> Result<()> {
        let entry = match self.store.get_meta(id) {
            Some(_) => self.store.get_entry(id).await?,
            None => None,
        };
        let Some(KnowledgeEntry { meta, body }) = entry else {
            self.remove_doc(id);
            return Ok(());
        };
        let body: Rc<str> = body.into();
        self.bodies.borrow_mut().insert(id.to_owned(), body.clone());
        self.openings.borrow_mut().remove(id);
        let author = format!("{} {}", meta.author.as_deref().unwrap_or_default(), meta.handle.as_deref().unwrap_or_default());
        let fields = [
            Bm25Field { tokens: tokenize(&meta.title), weight: 3.0 },
            Bm25Field { tokens: tokenize(&body), weight: 1.0 },
            Bm25Field { tokens: tokenize(&author), weight: 2.0 },
        ];
        // The vector index keys its cache on the text it embeds (header and body), never on the hash the metadata claims: a hand-edited file must not
        // file vectors under another body.
        self.vectors.set_entry(id, VectorEntryText { title: meta.title, author: meta.author, handle: meta.handle, kind: meta.kind, body });
        self.bm25.borrow_mut().add(id, &fields);
        Ok(())
    }

    fn remove_doc(&self, id: &str) {
        self.bodies.borrow_mut().shift_remove(id);
        self.openings.borrow_mut().remove(id);
        self.bm25.borrow_mut().remove(id);
        self.vectors.remove_entry(id);
    }
}

// Ranking helpers

/// Highest first.
fn highest(x: f64, y: f64) -> Ordering {
    y.partial_cmp(&x).unwrap_or(Ordering::Equal)
}

/// The best scores first, then by id.
fn best_first(scores: IndexMap<String, f64>) -> Vec<(String, f64)> {
    let mut sorted: Vec<(String, f64)> = scores.into_iter().collect();
    sort::sort_by(&mut sorted, |a, b| highest(a.1, b.1).then_with(|| str16::compare(&a.0, &b.0)));
    sorted
}

/// Reciprocal-rank fusion: Σ weight / (k + rank), rank from 1. Insertion order is best first.
fn fuse(lists: &[(&[String], f64)]) -> IndexMap<String, f64> {
    let mut scores: IndexMap<String, f64> = IndexMap::new();
    for (list, weight) in lists {
        for (index, id) in list.iter().enumerate() {
            *scores.entry(id.clone()).or_default() += weight / (RRF_K + index as f64 + 1.0);
        }
    }
    best_first(scores).into_iter().collect()
}

/// The `recent` sort's boost: 0.5 + 0.5 · 2^(−age_days/90), age from `posted_at`, else `saved_at`.
fn recency_factor(meta: &KnowledgeEntryMeta, now: f64) -> f64 {
    let mut at = date::parse(meta.posted_at.as_deref().unwrap_or(&meta.saved_at));
    if at.is_nan() {
        at = date::parse(&meta.saved_at);
    }
    if at.is_nan() {
        return 0.5;
    }
    let age_days = ((now - at) / DAY_MS).max(0.0);
    0.5 + 0.5 * 2.0_f64.powf(-age_days / RECENCY_HALF_LIFE_DAYS)
}

/// Maximal marginal relevance over a ranked list (best first): greedily pick the entry maximizing λ·rel − (1−λ)·max cosine to those already picked, rel =
/// rank / best rank. An entry without a vector has similarity 0 to everything. Deterministic: ties keep the ranked order.
fn mmr(ranked: Vec<Ranked>, vector_of: impl Fn(&str) -> Option<Rc<[f32]>>) -> Vec<Ranked> {
    let n = ranked.len();
    if n <= 2 {
        return ranked;
    }
    let best = ranked[0].rank;
    let rel: Vec<f64> = ranked.iter().map(|item| if best > 0.0 { item.rank / best } else { 0.0 }).collect();
    let vectors: Vec<Option<Rc<[f32]>>> = ranked.iter().map(|item| vector_of(&item.id)).collect();
    let mut max_sim = vec![f64::NEG_INFINITY; n];
    let mut taken = vec![false; n];
    let mut out: Vec<Ranked> = Vec::with_capacity(n);
    let mut last: Option<usize> = None;
    for _ in 0..n {
        if let Some(last) = last {
            for i in (0..n).filter(|i| !taken[*i]) {
                let sim = vectors[last].as_ref().zip(vectors[i].as_ref()).map_or(0.0, |(lv, v)| dot_of(v, lv));
                if sim > max_sim[i] {
                    max_sim[i] = sim;
                }
            }
        }
        let mut pick = None;
        let mut pick_score = f64::NEG_INFINITY;
        for i in (0..n).filter(|i| !taken[*i]) {
            let score = MMR_LAMBDA * rel[i] - if last.is_some() { (1.0 - MMR_LAMBDA) * max_sim[i] } else { 0.0 };
            if score > pick_score {
                (pick, pick_score) = (Some(i), score);
            }
        }
        let Some(pick) = pick else { break };
        taken[pick] = true;
        out.push(ranked[pick].clone());
        last = Some(pick);
    }
    out
}

/// The spec's match bands. s = best-chunk cosine (meaning) or cosine to the example target (similar), `None` without embeddings; c = share of the query's
/// distinct tokens in the entry.
fn match_band(s: Option<f64>, c: f64, via: &[KnowledgeMatchSignal], thresholds: Option<KnowledgeVectorThresholds>) -> KnowledgeMatchBand {
    let close = |bar: fn(&KnowledgeVectorThresholds) -> f64| s.zip(thresholds).is_some_and(|(s, thresholds)| s >= bar(&thresholds));
    if close(|thresholds| thresholds.strong) || (c == 1.0 && via.len() >= 2) {
        KnowledgeMatchBand::Strong
    } else if close(|thresholds| thresholds.good) || c >= 0.5 || via.contains(&KnowledgeMatchSignal::Concept) {
        KnowledgeMatchBand::Good
    } else {
        KnowledgeMatchBand::Weak
    }
}

/// The clause of `text` around the bytes `start..end`: up to a semicolon, a line break, or a sentence end before a space.
fn clause_around(text: &str, start: usize, end: usize) -> &str {
    // Whether a clause ends at a character, given the one after it.
    let ends = |c: char, next: Option<char>| matches!(c, ';' | '\n') || (matches!(c, '.' | '!' | '?') && next.is_none_or(str16::is_whitespace));
    let mut from = start;
    let mut next = text[start..].chars().next();
    for (at, c) in text[..start].char_indices().rev() {
        if ends(c, next) {
            break;
        }
        (from, next) = (at, Some(c));
    }
    let mut rest = text[end..].char_indices().peekable();
    let mut to = text.len();
    while let Some((at, c)) = rest.next() {
        if ends(c, rest.peek().map(|(_, next)| *next)) {
            to = end + at;
            break;
        }
    }
    &text[from..to]
}

/// Other forms a query token may take in an entry: "warm" → "warming", "warmed"; "use" → "using", "used"; "warming" → "warm", "warme".
fn term_forms(term: &str) -> Vec<String> {
    let length = str16::len(term);
    if let Some(root) = term.strip_suffix("ing").filter(|_| length > 5) {
        return vec![root.to_owned(), format!("{root}e")];
    }
    if let Some(root) = term.strip_suffix("ed").filter(|_| length > 4) {
        return vec![root.to_owned(), format!("{root}e")];
    }
    if re!(r"\d").test(term) || length < 3 {
        return Vec::new();
    }
    match term.strip_suffix('e') {
        Some(root) => vec![format!("{root}ing"), format!("{term}d")],
        None => vec![format!("{term}ing"), format!("{term}ed")],
    }
}

/// The passage a hit shows (its chunk's index and span): of an entry's chunks, the one whose cosine to the query plus [`PASSAGE_TERMS_WEIGHT`] × how much
/// of the query it holds ([`passage_score`]: its words, each in any of its forms or synonyms, and a stated duration or number when it asks how long or how
/// many) is best (the best by cosine on a tie). Cosine alone picks, in a long survey, whichever chunk sits nearest the query's topic; the query's own words
/// say which one answers it.
fn query_passage(hit: &KnowledgeVectorHit, body: &str, groups: &[Vec<String>], shape: Option<AnswerShape>) -> (usize, TextSpan) {
    let mut best = (hit.chunk, hit.span);
    let Some(chunks) = hit.chunk_scores.as_ref().filter(|chunks| chunks.len() >= 2 && !groups.is_empty()) else { return best };
    let mut best_score = f64::NEG_INFINITY;
    let asked = match shape {
        Some(AnswerShape::Duration) => 2.0,
        Some(AnswerShape::Count) => 0.5,
        None => 0.0,
    };
    let most = groups.len() as f64 + asked;
    for (chunk, scored) in chunks.iter().enumerate() {
        let text = str16::slice(body, scored.span.start as i64, scored.span.end as i64);
        let total = scored.score + (PASSAGE_TERMS_WEIGHT * passage_score(&text, groups, shape)) / most;
        if total > best_score + 1e-9 || ((total - best_score).abs() <= 1e-9 && chunk == hit.chunk) {
            best_score = total;
            best = (chunk, scored.span);
        }
    }
    best
}

/// Distinct query words as typed (lowercased) with their tokens; words that tokenize to nothing (stopwords) are left out.
fn query_words(query: &str) -> Vec<QueryWord> {
    let lower = query.to_lowercase();
    let words: IndexSet<&str> = re!(r"[\p{L}\p{M}\p{N}]+", "gu").match_strs(&lower).into_iter().collect();
    words.into_iter().map(|word| QueryWord { word: word.to_owned(), tokens: tokenize(word) }).filter(|word| !word.tokens.is_empty()).collect()
}

fn first_words(text: &str, count: usize) -> String {
    re!(r"\S+", "g").match_all(text).take(count).map(|found| found.text()).collect::<Vec<_>>().join(" ")
}

fn dot_of(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).fold(0.0, |sum, (x, y)| sum + f64::from(*x) * f64::from(*y))
}

/// The L2-normalized mean of the vectors; `None` when there is none, or it is zero.
fn normalized_mean(vectors: &[Rc<[f32]>]) -> Option<Vec<f32>> {
    let mut mean = vec![0.0_f32; vectors.first()?.len()];
    for vector in vectors {
        for (sum, x) in mean.iter_mut().zip(vector.iter()) {
            *sum = (f64::from(*sum) + f64::from(*x) / vectors.len() as f64) as f32;
        }
    }
    let norm = dot_of(&mean, &mean).sqrt();
    if norm.is_nan() || norm <= 1e-9 {
        return None;
    }
    Some(mean.iter().map(|x| (f64::from(*x) / norm) as f32).collect())
}

fn example_ids(value: Option<&[String]>, what: &str) -> Result<Vec<String>> {
    let value = value.unwrap_or_default();
    if value.len() > KNOWLEDGE_SIMILAR_MAX_EXAMPLES {
        return Err(invalid(format!("At most {KNOWLEDGE_SIMILAR_MAX_EXAMPLES} entries in {what}.")));
    }
    Ok(value.iter().map(|id| str16::trim(id).to_owned()).collect::<IndexSet<_>>().into_iter().collect())
}

fn clamp_limit(value: Option<i64>, fallback: usize, max: usize) -> usize {
    value.map_or(fallback, |value| value.clamp(1, max as i64) as usize)
}

/// By `(saved_at, id)`.
fn newest_first(a: (&str, &str), b: (&str, &str)) -> Ordering {
    intl::locale_compare(b.0, a.0).then_with(|| str16::compare(b.1, a.1))
}
fn newest_meta(a: &KnowledgeEntryMeta, b: &KnowledgeEntryMeta) -> Ordering {
    newest_first((&a.saved_at, &a.id), (&b.saved_at, &b.id))
}

// Cursors

fn not_issued() -> rt::Error {
    invalid("The cursor is not one this server issued.")
}

fn encode_cursor(meta: &KnowledgeEntryMeta) -> String {
    base64::encode_url(json::stringify(&(&meta.saved_at, &meta.id)))
}

/// The `(saved_at, id)` of the last entry shown.
fn decode_cursor(cursor: &str) -> Result<(String, String)> {
    let value = json::parse(&buffer::to_utf8(&base64::decode(cursor))).unwrap_or_default();
    match value.as_array().map(Vec::as_slice) {
        Some([json::Value::String(saved_at), json::Value::String(id), ..]) => Ok((saved_at.clone(), id.clone())),
        _ => Err(not_issued()),
    }
}

fn encode_search_cursor(offset: usize, fingerprint: &str) -> String {
    base64::encode_url(json::stringify(&json!({ "v": 1, "o": offset, "h": fingerprint })))
}

fn decode_search_cursor(cursor: &str) -> Result<SearchCursor> {
    let value = json::parse(&buffer::to_utf8(&base64::decode(cursor))).unwrap_or_default();
    let offset = json::get_int(&value, &["o"]).filter(|offset| (0..=KNOWLEDGE_SEARCH_MAX_RESULTS as i64).contains(offset));
    match (json::get_num(&value, &["v"]), offset, json::get_str(&value, &["h"])) {
        (Some(1.0), Some(offset), Some(h)) => Ok(SearchCursor { offset: offset as usize, fingerprint: h.to_owned() }),
        _ => Err(not_issued()),
    }
}

/// Hash of the normalized request and the caller's visibility: a cursor only continues the search that issued it.
#[allow(clippy::too_many_arguments)]
fn search_fingerprint(
    query: &str,
    narrow: Option<&[String]>,
    filter: &KnowledgeEntryFilter,
    similar_to: &[String],
    unlike: &[String],
    sort: KnowledgeSearchSort,
    diverse: bool,
    visibility: &KnowledgeVisibility,
) -> String {
    let sorted = |values: &[String]| {
        let mut values = values.to_vec();
        sort::sort(&mut values);
        values
    };
    let key = json::stringify(&json!([
        re!(r"\s+", "g").replace(query, " "),
        narrow.map(sorted),
        filter_key(filter),
        sorted(similar_to),
        sorted(unlike),
        sort,
        diverse,
        match visibility {
            KnowledgeVisibility::All => json!("all"),
            KnowledgeVisibility::Collections { ids } => json!(sorted(ids)),
        },
    ]));
    let mut hash = crypto::sha256().update(key).digest_base64url();
    hash.truncate(22);
    hash
}

#[cfg(test)]
#[path = "search_test.rs"]
mod search_test;
