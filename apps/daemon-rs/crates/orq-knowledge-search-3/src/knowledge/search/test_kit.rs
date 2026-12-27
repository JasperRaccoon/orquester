//! What several tests of this crate share.
use super::test_fakes::{FakeEmbedder, FakeStore, load_graph, node, silent_logger};
use async_trait::async_trait;
use orq_api_5::api_pkg::{KnowledgeEntrySummary, KnowledgeSearchHit, KnowledgeVisibility, knowledge_citation};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL;
use orq_knowledge_linking_1::knowledge::ports::{
    KnowledgePairCheck, KnowledgePairCheckVerdict, KnowledgePairChecksPort, KnowledgeVectorHit, KnowledgeVectorIndex, KnowledgeVectorThresholds,
};
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptPause;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::FakeVectorIndex;
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphOptions};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope, visible_collections};
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarity, KnowledgeSimilarityOptions};
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, OnnxEmbedderOptions, OnnxSentenceEmbedder};
use rt::json::Value;
use rt::events::Subscription;
use rt::{Result, date};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// The texts, owned.
pub(crate) fn strings<T: AsRef<str>>(items: impl IntoIterator<Item = T>) -> Vec<String> {
    items.into_iter().map(|item| item.as_ref().to_owned()).collect()
}

/// The entries' `source_files`: `<id>.md` each.
pub(crate) fn files(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| format!("{id}.md")).collect()
}

/// A caller who sees these collections.
pub(crate) fn only(ids: &[&str]) -> KnowledgeVisibility {
    KnowledgeVisibility::Collections { ids: strings(ids) }
}

/// Resolves in a later millisecond. A vector cache file is named by the millisecond it was started in, so one started in the same millisecond as the
/// cache it replaces would take over its file.
pub(crate) async fn next_ms() {
    let now = rt::time::now_ms();
    while rt::time::now_ms() <= now {
        rt::time::sleep(1).await;
    }
}

/// A pause that does not wait.
pub(crate) fn no_pause() -> ConceptPause {
    Rc::new(|| Box::pin(async {}))
}

/// A graph over the store's entries.
pub(crate) fn graph_over(store: &Rc<FakeStore>) -> Rc<KnowledgeGraph> {
    KnowledgeGraph::new(KnowledgeGraphOptions { entries: store.lookup(), logger: Some(silent_logger()) })
}

/// Similarity over these, its summaries without a snippet or links.
pub(crate) fn similarity_options(store: &Rc<FakeStore>, graph: &Rc<KnowledgeGraph>, index: Rc<dyn KnowledgeVectorIndex>) -> KnowledgeSimilarityOptions {
    let bodies = store.clone();
    KnowledgeSimilarityOptions {
        store: store.clone(),
        graph: graph.clone(),
        index: Rc::new(move || Some(index.clone())),
        summary: Rc::new(|meta, scope| {
            let mut summary = KnowledgeEntrySummary { meta: meta.clone(), citation: knowledge_citation(meta), ..Default::default() };
            summary.meta.collections = visible_collections(meta, scope);
            summary
        }),
        body: Rc::new(move |id| bodies.entries.borrow().get(id).map(|entry| entry.body.as_str().into())),
        naming: None,
        pair_checks: None,
        pair_checks_revision: None,
        now: None,
    }
}

/// A hit's entry id; `None` for a concept.
pub(crate) fn entry_id(hit: &KnowledgeSearchHit) -> Option<&str> {
    match hit {
        KnowledgeSearchHit::Entry(hit) => Some(&hit.entry.meta.id),
        KnowledgeSearchHit::Concept(_) => None,
    }
}

/// The directory of the pinned model's files (ORQUESTER_KG_MODEL_DIR, a transformers.js `localModelPath`); the test is skipped without one.
pub(crate) fn model_dir() -> Option<String> {
    let dir = std::env::var("ORQUESTER_KG_MODEL_DIR").ok().filter(|dir| !dir.is_empty());
    if dir.is_none() {
        eprintln!("skipped: set ORQUESTER_KG_MODEL_DIR to a dir holding {} to run", EMBEDDING_MODEL.id);
    }
    dir
}

/// The pinned model over the files in `model_dir`.
pub(crate) fn pinned(model_dir: String) -> Rc<OnnxSentenceEmbedder> {
    OnnxSentenceEmbedder::new(OnnxEmbedderOptions {
        model_dir,
        model_id: EMBEDDING_MODEL.id.clone(),
        dimensions: EMBEDDING_MODEL.dimensions as usize,
        max_tokens: Some(EMBEDDING_MODEL.max_tokens),
        query_prefix: Some(EMBEDDING_MODEL.query_prefix.clone()),
        passage_prefix: Some(EMBEDDING_MODEL.passage_prefix.clone()),
        thresholds: Some(EMBEDDING_MODEL.thresholds),
        ..Default::default()
    })
}

/// `embedder.embed = …`, which sees the batch first and then lets the fake's own `embed` answer.
pub(crate) fn watch_embed(embedder: &Rc<FakeEmbedder>, seen: impl Fn(&[String], KnowledgeEmbedKind) + 'static) {
    let own = Rc::downgrade(embedder);
    let seen = Rc::new(seen);
    embedder.embed_with.replace(Some(Rc::new(move |texts, kind| {
        let (own, seen) = (own.clone(), seen.clone());
        Box::pin(async move {
            seen(&texts, kind);
            own.upgrade().expect("the embedder lives").embed_texts(&texts, kind).await as Result<_>
        })
    })));
}

/// `[…].sort()` of these.
pub(crate) fn sorted<T: AsRef<str>>(items: impl IntoIterator<Item = T>) -> Vec<String> {
    let mut items = strings(items);
    items.sort();
    items
}

// What the similarity and insights tests share: a store with the SEO (`kc_seo`) and Ads (`kc_ads`) collections, a graph and a fake vector index, whose
// entries go by short names (`ke("p1")`).

pub(crate) const DIMS: usize = 16;

/// The id of the entry with this short name.
pub(crate) fn ke(name: &str) -> String {
    format!("ke_{name:0>12}")
}
/// The short name of the entry with this id.
pub(crate) fn short(id: &str) -> &str {
    id.trim_start_matches("ke_").trim_start_matches('0')
}
/// The `source_files` of the entries with these short names.
pub(crate) fn files_of(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| format!("{}.md", ke(name))).collect()
}
/// A concept linked to the entries with these short names; its type is the id's part before "-".
pub(crate) fn on(id: &str, name: &str, entries: &[&str]) -> Value {
    node(id, name, &files_of(entries), json!({}))
}
pub(crate) fn typed(id: &str, name: &str, entries: &[&str], r#type: &str) -> Value {
    node(id, name, &files_of(entries), json!({ "type": r#type }))
}

/// Linking's pair checks, as a test fills them in.
#[derive(Default)]
pub(crate) struct PairChecks {
    checks: RefCell<Vec<KnowledgePairCheck>>,
    revision: Cell<i64>,
}
impl PairChecks {
    /// A check of two entries, by short name, ids sorted as the port gives them; the revision stays.
    pub(crate) fn push(&self, x: &str, y: &str, verdict: KnowledgePairCheckVerdict, note: Option<&str>) {
        let (x, y) = (ke(x), ke(y));
        let (a, b) = if x < y { (x, y) } else { (y, x) };
        let checked_at = "2026-10-27T00:00:00.000Z".to_owned();
        self.checks.borrow_mut().push(KnowledgePairCheck { a, b, verdict, note: note.map(Into::into), checked_at });
    }
    pub(crate) fn contradicts(&self, x: &str, y: &str, note: &str) {
        self.push(x, y, KnowledgePairCheckVerdict::Contradicts, Some(note));
    }
    /// Move their revision.
    pub(crate) fn changed(&self) {
        self.revision.set(self.revision.get() + 1);
    }
    pub(crate) fn revision(&self) -> i64 {
        self.revision.get()
    }
}
impl KnowledgePairChecksPort for PairChecks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        self.checks.borrow().clone()
    }
    fn get(&self, a: &str, b: &str) -> Option<KnowledgePairCheck> {
        let of_both = |check: &&KnowledgePairCheck| (check.a == a && check.b == b) || (check.a == b && check.b == a);
        self.checks.borrow().iter().rev().find(of_both).cloned()
    }
    fn on_change(&self, _listener: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| {})
    }
}

/// The fake index, counting the reads of its embedded ids: a similarity graph drawn is one, and novelty makes none.
struct CountedIndex {
    index: Rc<FakeVectorIndex>,
    drawn: Rc<Cell<usize>>,
}
#[async_trait(?Send)]
impl KnowledgeVectorIndex for CountedIndex {
    fn model_id(&self) -> Option<String> {
        self.index.model_id()
    }
    fn thresholds(&self) -> Option<KnowledgeVectorThresholds> {
        self.index.thresholds()
    }
    async fn embed_query(&self, text: &str) -> Result<Option<Rc<[f32]>>> {
        self.index.embed_query(text).await
    }
    fn search(&self, query: &[f32], accept: &dyn Fn(&str) -> bool, limit: usize, minimum: Option<f64>) -> Vec<KnowledgeVectorHit> {
        self.index.search(query, accept, limit, minimum)
    }
    fn entry_vector(&self, entry_id: &str) -> Option<Rc<[f32]>> {
        self.index.entry_vector(entry_id)
    }
    fn embedded_ids(&self) -> Rc<[String]> {
        self.drawn.set(self.drawn.get() + 1);
        self.index.embedded_ids()
    }
    fn generation(&self) -> i64 {
        self.index.generation()
    }
}

pub(crate) struct Setup {
    pub(crate) store: Rc<FakeStore>,
    pub(crate) graph: Rc<KnowledgeGraph>,
    /// Thresholds: minimum 0.3, good 0.5, strong 0.7, duplicate 0.9.
    pub(crate) index: Rc<FakeVectorIndex>,
    pub(crate) index_on: Rc<Cell<bool>>,
    /// Reads of the index's embedded ids.
    pub(crate) drawn: Rc<Cell<usize>>,
    /// The similarity's clock (background draws are spaced by it).
    pub(crate) now: Rc<Cell<i64>>,
    pub(crate) checks: Rc<PairChecks>,
    /// Phrase → the entries whose text names it (`naming`).
    pub(crate) named: Rc<RefCell<HashMap<String, Vec<String>>>>,
    pub(crate) options: KnowledgeSimilarityOptions,
    pub(crate) similarity: Rc<KnowledgeSimilarity>,
    pub(crate) all: KnowledgeScope,
    pub(crate) seo_only: KnowledgeScope,
}
pub(crate) fn setup() -> Setup {
    let store = FakeStore::new();
    store.collection("kc_seo", "SEO");
    store.collection("kc_ads", "Ads");
    let graph = graph_over(&store);
    let index = Rc::new(FakeVectorIndex::new());
    let (index_on, drawn) = (Rc::new(Cell::new(true)), Rc::<Cell<usize>>::default());
    let now = Rc::new(Cell::new(date::parse("2026-10-27T12:00:00.000Z") as i64));
    let checks = Rc::<PairChecks>::default();
    let named: Rc<RefCell<HashMap<String, Vec<String>>>> = Rc::default();
    let counted: Rc<dyn KnowledgeVectorIndex> = Rc::new(CountedIndex { index: index.clone(), drawn: drawn.clone() });
    let on = index_on.clone();
    let (port, revision) = (checks.clone(), checks.clone());
    let (naming, clock) = (named.clone(), now.clone());
    let options = KnowledgeSimilarityOptions {
        index: Rc::new(move || on.get().then(|| counted.clone())),
        naming: Some(Rc::new(move |phrase| naming.borrow().get(phrase).cloned().unwrap_or_default())),
        pair_checks: Some(Rc::new(move || Some(port.clone() as Rc<dyn KnowledgePairChecksPort>))),
        pair_checks_revision: Some(Rc::new(move || revision.revision())),
        now: Some(Rc::new(move || clock.get())),
        ..similarity_options(&store, &graph, index.clone())
    };
    let similarity = KnowledgeSimilarity::new(options.clone());
    let scope = |visibility: &KnowledgeVisibility| knowledge_scope(visibility, ["kc_seo", "kc_ads"], None);
    let (all, seo_only) = (scope(&KnowledgeVisibility::All), scope(&only(&["kc_seo"])));
    Setup { store, graph, index, index_on, drawn, now, checks, named, options, similarity, all, seo_only }
}
impl Setup {
    /// A caller who sees these, over the store's collections now, narrowed to `narrow`.
    pub(crate) fn scope(&self, visibility: &KnowledgeVisibility, narrow: Option<&[&str]>) -> KnowledgeScope {
        let known = strings(self.store.collections.borrow().iter().map(|collection| &collection.id));
        knowledge_scope(visibility, known, narrow.map(strings).as_deref())
    }
    pub(crate) fn set(&self, name: &str, vector: Vec<f32>) {
        self.index.set(&ke(name), [vector]);
    }
    pub(crate) async fn load(&self, nodes: &[Value], edges: &[Value]) {
        load_graph(&self.graph, nodes, edges).await.unwrap();
    }
}

/// The performance fixtures' random numbers, the same on every run.
pub(crate) fn prng(seed: u32) -> impl FnMut() -> f64 {
    let mut s = seed;
    move || {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(s) / 4_294_967_296.0
    }
}

/// The performance fixtures' record ids: `n` in base 32, padded to `width`.
pub(crate) fn record_id(prefix: &str, n: usize, width: usize) -> String {
    format!("{prefix}{:0>width$}", rt::num::to_string_radix(n as f64, 32))
}
