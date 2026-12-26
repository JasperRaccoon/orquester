//! Port of apps/daemon/src/knowledge/search/vector-index.ts
use super::embedder::KnowledgeEmbedderSource;
use async_trait::async_trait;
use orq_api_5::api_pkg::KnowledgeEntry;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeVectorHit, KnowledgeVectorIndex, KnowledgeVectorThresholds};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::{Promise, Result};
use std::rc::{Rc, Weak};

/// Chunks a save waits to embed (~0.1 s each on two CPU threads); the rest are embedded after it returns.
pub const SYNC_EMBED_CHUNKS: usize = 12;
/// The longest a save waits for those embeddings (spec: a save returns within about 2 s). The first one after a start also loads the model;
/// whatever is not done by then finishes in the background, and the entry is searchable by text meanwhile.
pub const SYNC_EMBED_WAIT_MS: i64 = 1_200;

/// What an entry's vectors are computed from: the fields of its embedding header, and its body (shared with the caller, not copied).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VectorEntryText {
    pub title: String,
    pub author: Option<String>,
    pub handle: Option<String>,
    pub kind: String,
    pub body: Rc<str>,
}
impl From<&KnowledgeEntry> for VectorEntryText {
    fn from(entry: &KnowledgeEntry) -> Self {
        let meta = &entry.meta;
        Self { title: meta.title.clone(), author: meta.author.clone(), handle: meta.handle.clone(), kind: meta.kind.clone(), body: entry.body.as_str().into() }
    }
}

/// Options of [`InProcessVectorIndex::new`].
#[derive(Clone)]
pub struct InProcessVectorIndexOptions {
    pub embedders: Rc<dyn KnowledgeEmbedderSource>,
    /// `knowledge_index_dir(appdir)`: the disposable vector cache.
    pub index_dir: String,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// The in-process [`KnowledgeVectorIndex`] (retrieval spec, "The vector index port"): every entry's chunk vectors in memory, filled from the
/// on-disk `VectorCache` and by an embed queue (saves first, then a once-per-model backfill), scored brute force. Each chunk is embedded as a
/// passage with its entry's context header; queries are embedded as queries.
///
/// Vectors are only answered for the current, usable embedder's model: while there is none (no runtime, or the model failed) every read is
/// empty and callers fall back to text.
pub struct InProcessVectorIndex {
    embedders: Rc<dyn KnowledgeEmbedderSource>,
    index_dir: String,
    logger: Rc<dyn KnowledgeLogger>,
    this: Weak<Self>,
}
impl InProcessVectorIndex {
    pub fn new(options: InProcessVectorIndexOptions) -> Rc<Self> {
        todo!()
    }
    /// Follow runtime changes: a new embedder is tried afresh and backfilled once: at once when the entries are loaded
    /// ([`Self::backfill_all`]), else by the first query or save.
    pub fn start(&self) {
        todo!()
    }
    /// Stop embedding: release every waiter, finish the step in flight, flush the cache.
    pub async fn stop(&self) {
        todo!()
    }
    /// Resolves once queued embedding has finished (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }
    /// Every entry is tracked (the start has loaded them): attach cached vectors and embed the rest in the background, now and whenever the
    /// embedder changes, so similar entries, duplicates and the similarity graph fill without waiting for a search. Starts at once; resolves
    /// once the cached vectors are attached.
    pub fn backfill_all(&self) -> Promise<()> {
        todo!()
    }
    /// Track an entry's text. Unchanged header and body keep its vectors; otherwise it is re-chunked and its vectors are dropped until it is
    /// embedded again (from the cache when the key is there). Does not embed: see [`Self::embed_for_save`], [`Self::backfill`].
    pub fn set_entry(&self, id: &str, entry: VectorEntryText) {
        todo!()
    }
    /// Stop tracking an entry.
    pub fn remove_entry(&self, id: &str) {
        todo!()
    }
    /// The entry's chunk count (0 when unknown).
    pub fn chunk_count(&self, id: &str) -> usize {
        todo!()
    }
    /// Attach cached vectors to every entry now (reading the cache does not load the model).
    pub async fn load_cached(&self) {
        todo!()
    }
    /// Embed these entries first. Resolves when (up to [`SYNC_EMBED_CHUNKS`] chunks in total, and for at most [`SYNC_EMBED_WAIT_MS`], so a
    /// save stays fast) they are embedded; the rest is embedded in the background.
    pub async fn embed_for_save(&self, ids: &[String]) {
        todo!()
    }
    /// Embed every entry still missing vectors, in the background (once per model; see [`Self::backfill_all`]; queries ask again).
    pub fn backfill(&self) {
        todo!()
    }
    /// Drop cached rows no entry uses any more (after deletes and the backfill).
    pub async fn retain(&self) {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeVectorIndex for InProcessVectorIndex {
    fn model_id(&self) -> Option<String> {
        todo!()
    }
    fn thresholds(&self) -> Option<KnowledgeVectorThresholds> {
        todo!()
    }
    /// Never fails: a failing model is logged once and answers `None` from then on.
    async fn embed_query(&self, text: &str) -> Result<Option<Rc<[f32]>>> {
        todo!()
    }
    fn search(&self, query: &[f32], accept: &dyn Fn(&str) -> bool, limit: usize, minimum: Option<f64>) -> Vec<KnowledgeVectorHit> {
        todo!()
    }
    /// The cached mean vector.
    fn entry_vector(&self, entry_id: &str) -> Option<Rc<[f32]>> {
        todo!()
    }
    fn embedded_ids(&self) -> Rc<[String]> {
        todo!()
    }
    fn generation(&self) -> i64 {
        todo!()
    }
}
