//! Port of apps/daemon/src/knowledge/search/search.ts
use super::concept_family_summaries::KnowledgeConceptFamilySummariesPort;
use super::concept_summaries::KnowledgeConceptSummariesPort;
use super::insights::{KnowledgeInsights, KnowledgeInsightsOptions};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    KnowledgeCollection, KnowledgeConceptDetail, KnowledgeEntriesQuery, KnowledgeEntriesResponse, KnowledgeEntry, KnowledgeEntryDetail, KnowledgeEntryMeta,
    KnowledgeEntrySummary, KnowledgeGraphQuery, KnowledgeGraphResponse, KnowledgeItemResponse, KnowledgeSearchRequest, KnowledgeSearchResponse,
    KnowledgeVisibility,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryChange, KnowledgePairChecksPort, KnowledgeStorePort, KnowledgeVectorIndex};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_search_1::knowledge::search::bm25::Bm25Index;
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope};
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarity, KnowledgeSimilarityOptions, KnowledgeSimilarityStore};
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedderSource;
use orq_knowledge_transfer_1::knowledge::search::vector_index::{InProcessVectorIndex, InProcessVectorIndexOptions};
use orq_knowledge_transfer_1::knowledge::store::store::KnowledgeStore;
use rt::events::Subscription;
use rt::{Promise, Result};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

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
    revision: std::cell::Cell<i64>,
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
    bm25: RefCell<Bm25Index>,
    vectors: Rc<InProcessVectorIndex>,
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
                bm25: RefCell::default(),
                vectors,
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
        todo!()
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
        todo!()
    }
    /// Unsubscribes, disconnects linking, and waits for what is running to finish.
    pub async fn stop(&self) {
        todo!()
    }
    /// Entries whose title or body names `phrase` (`names_phrase`), read through the keyword index; unscoped.
    pub fn entries_naming(&self, phrase: &str) -> Vec<String> {
        todo!()
    }
    /// Entries whose title or body states a claim's figure (`states_claim_number`), read through the keyword index; unscoped.
    pub fn entries_stating(&self, claim: &str) -> Vec<String> {
        todo!()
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
        todo!()
    }
    /// Resolves once the entries are loaded and their vectors attached or embedded (linking waits on it).
    pub async fn vectors_idle(&self) {
        todo!()
    }
    /// Resolves once queued text indexing and embedding have finished (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }

    // Search

    /// One page of hits. Fails with a `KnowledgeError`: `KNOWLEDGE_INVALID` for a bad request or a cursor of another search, `KNOWLEDGE_NOT_FOUND` for
    /// an example the caller cannot see, `KNOWLEDGE_UNKNOWN_COLLECTION`. What TS checks here of a value's type (a query that is text, a known `sort`)
    /// is in the request's type; a route that takes raw JSON checks it before.
    pub async fn search(&self, request: &KnowledgeSearchRequest, visibility: &KnowledgeVisibility) -> Result<KnowledgeSearchResponse> {
        todo!()
    }
    /// Each query token with the forms of it the entries hold ("warm" / "warming" / "warmed", "use" / "using") and its synonyms there (`QUERY_SYNONYMS`);
    /// the token itself first. A group matches as one word: BM25 scores the best of its terms, a passage holds it once.
    pub fn term_groups(&self, terms: &[String]) -> Vec<Vec<String>> {
        todo!()
    }

    // Read views

    /// The scope of a request, given its (already resolved) narrowing.
    pub fn scope(&self, visibility: &KnowledgeVisibility, narrow: Option<&[String]>) -> KnowledgeScope {
        knowledge_scope(visibility, self.store.list_collections().into_iter().map(|collection| collection.id), narrow)
    }
    /// An entry as the read views show it; `snippet`: its opening when `None`.
    pub fn summary(&self, meta: &KnowledgeEntryMeta, scope: &KnowledgeScope, snippet: Option<String>) -> KnowledgeEntrySummary {
        todo!()
    }
    /// Newest first; `collection` is an id, `unfiled`, or `None`. The filter params (comma-separated lists, ISO bounds) mean what they mean in search.
    pub async fn list_entries(&self, query: &KnowledgeEntriesQuery, visibility: &KnowledgeVisibility) -> Result<KnowledgeEntriesResponse> {
        todo!()
    }
    /// A visible entry with its concepts, related and similar entries and possible duplicates; `None` when hidden or unknown. With `even_if_hidden`, its
    /// collections, related and similar entries are still only the visible ones.
    pub async fn entry_detail(&self, id: &str, visibility: &KnowledgeVisibility, options: KnowledgeEntryDetailOptions) -> Result<Option<KnowledgeEntryDetail>> {
        todo!()
    }
    /// An entry (`ke_…`) or concept id; `None` when hidden or unknown. Its `graph_id` is `None`: the route names the graph.
    pub async fn item(&self, id: &str, visibility: &KnowledgeVisibility) -> Result<Option<KnowledgeItemResponse>> {
        todo!()
    }
    /// A visible concept with its visible entries (a Person's own first, then newest first), neighbours, summary and family; `None` when hidden or
    /// unknown.
    pub async fn concept_detail(&self, id: &str, visibility: &KnowledgeVisibility) -> Option<KnowledgeConceptDetail> {
        todo!()
    }
    /// `collections` is the contract's comma-separated list of ids (or `unfiled`). Fails with `KNOWLEDGE_NOT_FOUND` when nothing visible has the id of
    /// `focus`.
    pub fn graph_view(&self, query: &KnowledgeGraphQuery, visibility: &KnowledgeVisibility) -> Result<KnowledgeGraphResponse> {
        todo!()
    }
    /// Collection ids for refs (ids or exact names) the caller can see. A hidden collection is refused like an unknown one
    /// (`KNOWLEDGE_UNKNOWN_COLLECTION`), and the message lists only what the caller can see.
    pub fn resolve_visible(&self, refs: &[String], visibility: &KnowledgeVisibility, allow_unfiled: bool) -> Result<Vec<String>> {
        todo!()
    }
}
