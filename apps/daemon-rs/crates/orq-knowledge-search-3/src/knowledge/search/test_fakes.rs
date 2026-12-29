//! Port of apps/daemon/src/knowledge/search/test-fakes.ts
use super::search::KnowledgeSearchStore;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeCollection, KnowledgeColor, KnowledgeEntry, KnowledgeEntryMeta};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryChange, KnowledgeEntryChangeKind, KnowledgeVectorThresholds};
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphOptions};
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder, KnowledgeEmbedderSource};
use orq_knowledge_transfer_1::knowledge::store::normalize::knowledge_content_hash;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Map, Value};
use rt::time::MonotonicGuard;
use rt::{Error, LocalBoxFuture, Result, date, fs, os, path, re, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A graph over the store's entries.
pub fn graph_over(store: &Rc<FakeStore>) -> Rc<KnowledgeGraph> {
    KnowledgeGraph::new(KnowledgeGraphOptions { entries: store.lookup(), logger: Some(silent_logger()) })
}

/// Supply graph fixtures through the same JSONL boundary as myKG.
pub async fn load_graph(graph: &KnowledgeGraph, nodes: &[Value], edges: &[Value]) -> Result<()> {
    let lines = |records: &[Value]| records.iter().map(json::stringify).collect::<Vec<_>>().join("\n");
    let dir = fs::mkdtemp(&path::join(&[&os::tmpdir(), "kg-graph-fixture-"])).await?;
    let loaded = async {
        fs::write_file(&path::join(&[&dir, "nodes.jsonl"]), lines(nodes)).await?;
        fs::write_file(&path::join(&[&dir, "edges.jsonl"]), lines(edges)).await?;
        graph.load(&dir).await.map(|_| ())
    };
    let loaded = loaded.await;
    fs::rm(&dir, fs::RmOptions::new().recursive(true).force(true)).await?;
    loaded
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
        self.seq.set(self.seq.get() + 1);
        let at = date::iso(date::utc(2026, 9, 1, 0, 0, 0, 0) + self.seq.get() * 1000);
        let mut meta = KnowledgeEntryMeta {
            id: id.into(),
            title: str16::slice(body.split('\n').next().unwrap_or_default(), 0, 60).into_owned(),
            kind: "note".into(),
            saved_at: at.clone(),
            updated_at: at,
            collections: collections.iter().map(|collection| (*collection).to_owned()).collect(),
            content_hash: knowledge_content_hash(body),
            ..Default::default()
        };
        extra(&mut meta);
        let entry = KnowledgeEntry { meta, body: body.into() };
        let existed = self.entries.borrow_mut().insert(id.into(), entry.clone()).is_some();
        if !silent {
            let kind = if existed { KnowledgeEntryChangeKind::Edited } else { KnowledgeEntryChangeKind::Added };
            self.emit(&KnowledgeEntryChange { kind, entry_ids: vec![id.into()] });
        }
        entry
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
        self.calls.set(self.calls.get() + 1);
        self.kinds.borrow_mut().push(kind);
        self.texts.set(self.texts.get() + texts.len());
        if let Some(error) = &*self.fail_with.borrow() {
            return Err(error.clone());
        }
        Ok(texts.iter().map(|text| self.vector(text).into()).collect())
    }
    /// The L2-normalized vector of a text (`vector_with`'s when set).
    pub fn vector(&self, text: &str) -> Vec<f32> {
        let own = self.vector_with.borrow().clone();
        match own {
            Some(vector) => vector(text),
            None => self.word_vector(text),
        }
    }
    /// The class's own `vector`, whatever `vector_with` holds.
    pub fn word_vector(&self, text: &str) -> Vec<f32> {
        let mut v = vec![0.0_f32; self.dimensions];
        for word in re!("[a-z0-9]+", "g").match_strs(&text.to_lowercase()) {
            if let Some(group) = self.group.get(word) {
                v[*group] += 3.0;
            } else {
                let h = word.bytes().fold(0x811c_9dc5_u32, |h, byte| (h ^ u32::from(byte)).wrapping_mul(0x0100_0193));
                let at = &mut v[self.reserved + h as usize % (self.dimensions - self.reserved)];
                *at = (f64::from(*at) + 0.2) as f32;
            }
        }
        let norm = v.iter().fold(0.0, |sum, x| sum + f64::from(*x) * f64::from(*x)).sqrt();
        let norm = if norm == 0.0 { 1.0 } else { norm };
        v.iter().map(|x| (f64::from(*x) / norm) as f32).collect()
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
    let mut attributes = json!({ "name": { "value": name, "confidence": 1 } });
    let mut record = json!({ "id": id, "type": id.split('-').next(), "confidence": 0.9, "attributes": {}, "source_files": source_files });
    let extra = match extra {
        Value::Object(extra) => extra,
        _ => Map::new(),
    };
    for (key, value) in extra {
        if key == "attributes" {
            merge(&mut attributes, value);
        } else {
            record[&key] = value;
        }
    }
    record["attributes"] = attributes;
    record
}

/// `{ ...target, ...source }`.
fn merge(target: &mut Value, source: Value) {
    if let (Some(target), Value::Object(source)) = (target.as_object_mut(), source) {
        target.extend(source);
    }
}

/// A myKG-shaped edge record (`source_files: None` → no provenance field). TS's default `type` is "related_to".
pub fn edge(id: &str, from: &str, to: &str, source_files: Option<&[String]>, r#type: &str) -> Value {
    let mut record =
        json!({ "id": id, "type": r#type, "from": from, "to": to, "confidence": 0.8, "attributes": {}, "method": "llm_extraction" });
    if let Some(source_files) = source_files {
        record["source_files"] = json!(source_files);
    }
    record
}

/// CPU milliseconds of this thread, on which the daemon's event loop and a test's own work run. TS reads the process's (one process per test file there;
/// here the tests of a crate share one, so the process's would count its other tests). Excludes time descheduled by other test workers or a busy host.
pub fn cpu() -> f64 {
    let at = nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).map(std::time::Duration::from).unwrap_or_default();
    at.as_secs_f64() * 1_000.0
}

/// Median CPU of 3 runs of independent reference work; the checksum it answers (asserted finite and not 0) keeps that work observable.
pub fn cpu_floor(work: impl Fn() -> f64) -> f64 {
    let mut runs = [(); 3].map(|()| {
        let at = cpu();
        let sum = work();
        let elapsed = cpu() - at;
        assert!(sum.is_finite() && sum != 0.0);
        elapsed
    });
    runs.sort_by(f64::total_cmp);
    runs[1]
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
