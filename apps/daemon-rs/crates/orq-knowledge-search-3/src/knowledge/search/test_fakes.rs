//! Port of apps/daemon/src/knowledge/search/test-fakes.ts
use super::search::KnowledgeSearchStore;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeCollection, KnowledgeColor, KnowledgeEntry, KnowledgeEntryMeta};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryChange, KnowledgeEntryChangeKind, KnowledgeVectorThresholds};
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder, KnowledgeEmbedderSource};
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::Value;
use rt::time::MonotonicGuard;
use rt::{Error, LocalBoxFuture, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Supply graph fixtures through the same JSONL boundary as myKG.
pub async fn load_graph(graph: &KnowledgeGraph, nodes: &[Value], edges: &[Value]) -> Result<()> {
    todo!()
}

/// An in-memory store for search tests (the real store is covered by its own tests).
#[derive(Default)]
pub struct FakeStore {
    /// A test may change an entry in place; every read answers what is here now.
    pub entries: RefCell<IndexMap<String, KnowledgeEntry>>,
    pub collections: RefCell<Vec<KnowledgeCollection>>,
    changes: Emitter<KnowledgeEntryChange>,
    seq: Cell<i64>,
}
impl FakeStore {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    /// Adds a collection.
    pub fn collection(&self, id: &str, name: &str) -> KnowledgeCollection {
        let at = "2026-10-01T00:00:00.000Z".to_owned();
        let collection =
            KnowledgeCollection { id: id.into(), name: name.into(), description: String::new(), color: KnowledgeColor::Chart1, created_at: at.clone(), updated_at: at };
        self.collections.borrow_mut().push(collection.clone());
        collection
    }
    /// Adds (or replaces) an entry; emits `added` (or `edited`) unless `silent`. `extra` changes its default metadata (TS's `extra` fields; `|_| {}` for
    /// none): title = the body's first line (60 characters), kind "note", no author, handle, url or posted date, saved one second after the entry before.
    pub fn put(&self, id: &str, body: &str, collections: &[&str], extra: impl FnOnce(&mut KnowledgeEntryMeta), silent: bool) -> KnowledgeEntry {
        todo!()
    }
    pub fn remove(&self, id: &str) {
        self.entries.borrow_mut().shift_remove(id);
        self.emit(&KnowledgeEntryChange { kind: KnowledgeEntryChangeKind::Deleted, entry_ids: vec![id.into()] });
    }
    pub fn emit(&self, change: &KnowledgeEntryChange) {
        self.changes.emit(change);
    }
    /// `KnowledgeGraphOptions::entries` over this store.
    pub fn lookup(self: &Rc<Self>) -> Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>> {
        let store = self.clone();
        Rc::new(move |id| store.get_meta(id))
    }
}
impl KnowledgeSimilarityStore for FakeStore {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        self.entries.borrow().values().map(|entry| Rc::new(entry.meta.clone())).collect()
    }
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>> {
        self.entries.borrow().get(id).map(|entry| Rc::new(entry.meta.clone()))
    }
}
#[async_trait(?Send)]
impl KnowledgeSearchStore for FakeStore {
    async fn get_entry(&self, id: &str) -> Result<Option<KnowledgeEntry>> {
        Ok(self.entries.borrow().get(id).cloned())
    }
    fn on_change(&self, listener: Rc<dyn Fn(&KnowledgeEntryChange)>) -> Subscription {
        self.changes.on(move |change| listener(change))
    }
    fn list_collections(&self) -> Vec<KnowledgeCollection> {
        self.collections.borrow().clone()
    }
    fn resolve_collection(&self, reference: &str) -> Option<KnowledgeCollection> {
        let collections = self.collections.borrow();
        let name = rt::str16::trim(reference).to_lowercase();
        collections.iter().find(|c| c.id == reference).or_else(|| collections.iter().find(|c| c.name.to_lowercase() == name)).cloned()
    }
}

/// Options of [`FakeEmbedder::new`].
#[derive(Clone, Debug, Default)]
pub struct FakeEmbedderOptions {
    /// 32 when `None`.
    pub dimensions: Option<usize>,
    /// "fake/semantic" when `None`.
    pub model_id: Option<String>,
    /// Words that share a dimension; [`DEFAULT_GROUPS`] when `None`.
    pub groups: Option<Vec<Vec<String>>>,
    /// 0.25, 0.4, 0.6 and 0.92 when `None`.
    pub thresholds: Option<KnowledgeVectorThresholds>,
}

/// What a test puts in the place of [`FakeEmbedder`]'s `embed`.
pub type FakeEmbed = Rc<dyn Fn(Vec<String>, KnowledgeEmbedKind) -> LocalBoxFuture<'static, Result<Vec<Rc<[f32]>>>>>;

/// A deterministic "semantic" embedder: words in the same group land on the same dimension, so "ranking in ChatGPT" and "cited by AI answer engines" are
/// close without sharing a word. Other words hash onto the remaining dimensions.
pub struct FakeEmbedder {
    pub dimensions: usize,
    pub model_id: String,
    pub thresholds: KnowledgeVectorThresholds,
    /// `embed` calls, and the texts they carried ([`Self::embed_texts`] counts them).
    pub calls: Cell<usize>,
    pub texts: Cell<usize>,
    /// The kind of every `embed` call, in order.
    pub kinds: RefCell<Vec<KnowledgeEmbedKind>>,
    pub fail_with: RefCell<Option<Error>>,
    /// A test's `embedder.embed = …`; the original is [`Self::embed_texts`].
    pub embed_with: RefCell<Option<FakeEmbed>>,
    /// A test's `embedder.vector = …`.
    pub vector_with: RefCell<Option<Rc<dyn Fn(&str) -> Vec<f32>>>>,
    /// Word → dimension.
    group: IndexMap<String, usize>,
    /// Dimensions the groups take.
    reserved: usize,
}
impl FakeEmbedder {
    pub fn new(options: FakeEmbedderOptions) -> Rc<Self> {
        let groups = options.groups.unwrap_or_else(|| DEFAULT_GROUPS.iter().map(|group| group.iter().map(|word| (*word).to_owned()).collect()).collect());
        let reserved = groups.len();
        Rc::new(Self {
            dimensions: options.dimensions.unwrap_or(32),
            model_id: options.model_id.unwrap_or_else(|| "fake/semantic".into()),
            thresholds: options.thresholds.unwrap_or(KnowledgeVectorThresholds { minimum: 0.25, good: 0.4, strong: 0.6, duplicate: 0.92 }),
            calls: Cell::default(),
            texts: Cell::default(),
            kinds: RefCell::default(),
            fail_with: RefCell::default(),
            embed_with: RefCell::default(),
            vector_with: RefCell::default(),
            group: groups.into_iter().enumerate().flat_map(|(index, group)| group.into_iter().map(move |word| (word, index))).collect(),
            reserved,
        })
    }
    /// The class's own `embed`, whatever `embed_with` holds: counts the call, fails with `fail_with`, else one [`Self::vector`] per text.
    pub async fn embed_texts(&self, texts: &[String], kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>> {
        todo!()
    }
    /// The L2-normalized vector of a text (`vector_with`'s when set).
    pub fn vector(&self, text: &str) -> Vec<f32> {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeEmbedder for FakeEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn dimensions(&self) -> usize {
        self.dimensions
    }
    fn thresholds(&self) -> KnowledgeVectorThresholds {
        self.thresholds
    }
    async fn embed(&self, texts: &[String], kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>> {
        let own = self.embed_with.borrow().clone();
        match own {
            Some(embed) => embed(texts.to_vec(), kind).await,
            None => self.embed_texts(texts, kind).await,
        }
    }
}

const DEFAULT_GROUPS: &[&[&str]] = &[
    &["chatgpt", "llm", "ai", "perplexity", "gemini", "answer", "engines", "cited", "cite", "citations"],
    &["ranking", "rank", "visibility", "surface", "appear"],
    &["ads", "campaign", "cpc", "budget", "spend"],
    &["app", "ios", "android", "store", "screenshots"],
];

/// An embedder source whose embedder the test sets.
pub struct FakeEmbedderSource {
    pub embedder: RefCell<Option<Rc<dyn KnowledgeEmbedder>>>,
    changes: Emitter<()>,
}
impl FakeEmbedderSource {
    pub fn new(embedder: Option<Rc<dyn KnowledgeEmbedder>>) -> Rc<Self> {
        Rc::new(Self { embedder: RefCell::new(embedder), changes: Emitter::new() })
    }
    pub fn set(&self, embedder: Option<Rc<dyn KnowledgeEmbedder>>) {
        let previous = self.embedder.replace(embedder);
        drop(previous);
        self.changes.emit(&());
    }
}
#[async_trait(?Send)]
impl KnowledgeEmbedderSource for FakeEmbedderSource {
    fn current(&self) -> Option<Rc<dyn KnowledgeEmbedder>> {
        self.embedder.borrow().clone()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changes.on(move |()| listener())
    }
}

/// A logger that keeps its `warn` and `error` lines ([`silent_logger`]).
#[derive(Debug, Default)]
pub struct SilentLogger {
    pub lines: RefCell<Vec<String>>,
}
impl Logger for SilentLogger {
    fn warn(&self, line: &str) {
        self.lines.borrow_mut().push(line.into());
    }
    fn error(&self, line: &str) {
        self.lines.borrow_mut().push(line.into());
    }
}
pub fn silent_logger() -> Rc<SilentLogger> {
    Rc::default()
}

/// A myKG-shaped node record: type = the id's part before "-", confidence 0.9. `extra` (an object, `json!({})` for none): fields that replace these or
/// are added, its `attributes` added to the name's.
pub fn node(id: &str, name: &str, source_files: &[String], extra: Value) -> Value {
    todo!()
}

/// A myKG-shaped edge record (`source_files: None` → no provenance field). TS's default `type` is "related_to".
pub fn edge(id: &str, from: &str, to: &str, source_files: Option<&[String]>, r#type: &str) -> Value {
    todo!()
}

/// CPU milliseconds of this thread, on which the daemon's event loop and a test's own work run. TS reads the process's (one process per test file there;
/// here the tests of a crate share one, so the process's would count its other tests). Excludes time descheduled by other test workers or a busy host.
pub fn cpu() -> f64 {
    todo!()
}

/// Median CPU of 3 runs of independent reference work; the checksum it answers (asserted finite and not 0) keeps that work observable.
pub fn cpu_floor(work: impl Fn() -> f64) -> f64 {
    todo!()
}

/// Make a work slice expire after a fixed number of clock checks, until the guard is dropped: each `rt::time::monotonic_ms` read counts one, and
/// every `checks_per_slice` of them move the clock 40 ms.
pub fn work_clock(checks_per_slice: u32) -> MonotonicGuard {
    let checks = Cell::new(0_u32);
    rt::time::mock_monotonic(move || {
        checks.set(checks.get() + 1);
        f64::from(checks.get() / checks_per_slice) * 40.0
    })
}
