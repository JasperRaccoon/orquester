//! Port of apps/daemon/src/knowledge/search/vector-index.ts
use super::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder, KnowledgeEmbedderSource};
use super::text::{CHUNKER_VERSION, EMBEDDING_INPUT_VERSION, TextSpan, chunk_body, embedding_header, embedding_passage};
use super::vector_cache::{VectorCache, VectorCacheOptions};
use async_trait::async_trait;
use orq_api_5::api_pkg::KnowledgeEntry;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeChunkScore, KnowledgeVectorHit, KnowledgeVectorIndex, KnowledgeVectorThresholds};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use indexmap::IndexMap;
use rt::events::Subscription;
use rt::{Deferred, Error, Promise, Result, crypto, sort, str16};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

/// Docs embedded per worker step (small, so a query never waits long behind a backfill).
const EMBED_BATCH_DOCS: usize = 4;
/// Chunks per model call. The model runs one call at a time, so a query (or a save) waits for at most one call of this size, however long the
/// entries being embedded are.
const EMBED_CALL_CHUNKS: usize = 4;
const FLUSH_EVERY: usize = 64;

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

/// The vector cache key of an entry (retrieval spec, "Contextual chunks"): the sha256 of its embedding header and body, so a title, author,
/// handle or kind edit re-embeds and a relabel never does.
fn vector_cache_key(header: &str, body: &str) -> String {
    crypto::sha256().update(header).update("\0").update(body).digest_hex()
}

struct VectorDoc {
    id: String,
    /// [`vector_cache_key`] of `header` and `body`.
    key: String,
    header: String,
    body: Rc<str>,
    spans: Vec<TextSpan>,
    /// `None` until embedded.
    vectors: RefCell<Option<DocVectors>>,
}
struct DocVectors {
    /// `spans.len() * dimensions` floats.
    rows: Rc<[f32]>,
    model: String,
    /// The L2-normalized mean of `rows` (computed on first use).
    mean: Option<Rc<[f32]>>,
}
impl VectorDoc {
    /// The rows, when they are `model`'s.
    fn rows_of(&self, model: &str) -> Option<Rc<[f32]>> {
        self.vectors.borrow().as_ref().filter(|vectors| vectors.model == model).map(|vectors| vectors.rows.clone())
    }
}

/// The cache being opened, and the embedder it is opened for.
struct CacheOpening {
    embedder: Rc<dyn KnowledgeEmbedder>,
    done: Promise<Result<Rc<VectorCache>>>,
}

/// [`InProcessVectorIndex::embedded_ids`]'s last list: the generation and model it is of.
type EmbeddedIds = (i64, String, Rc<[String]>);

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
    docs: RefCell<IndexMap<String, Rc<VectorDoc>>>,
    unsubscribe: RefCell<Option<Subscription>>,
    stopped: Cell<bool>,
    changes: Cell<i64>,
    cache: RefCell<Option<Rc<VectorCache>>>,
    cache_opening: RefCell<Option<CacheOpening>>,
    failed_embedder: RefCell<Option<Rc<dyn KnowledgeEmbedder>>>,
    backfilled_model: RefCell<Option<String>>,
    embed_queue: RefCell<Vec<String>>,
    embed_waiters: RefCell<HashMap<String, Vec<Deferred<()>>>>,
    embed_worker: RefCell<Option<Promise<()>>>,
    /// Set by [`Self::backfill_all`]: every entry is tracked, so a new embedder is backfilled at once.
    entries_loaded: Cell<bool>,
    /// The cache load and backfill [`Self::backfill_all`] and embedder changes run, one after another.
    backfilling: RefCell<Option<Promise<()>>>,
    embedded: RefCell<Option<EmbeddedIds>>,
    this: Weak<Self>,
}
impl InProcessVectorIndex {
    pub fn new(options: InProcessVectorIndexOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            embedders: options.embedders,
            index_dir: options.index_dir,
            logger: options.logger.unwrap_or_else(rt::console::console),
            docs: RefCell::default(),
            unsubscribe: RefCell::default(),
            stopped: Cell::new(false),
            changes: Cell::new(0),
            cache: RefCell::default(),
            cache_opening: RefCell::default(),
            failed_embedder: RefCell::default(),
            backfilled_model: RefCell::default(),
            embed_queue: RefCell::default(),
            embed_waiters: RefCell::default(),
            embed_worker: RefCell::default(),
            entries_loaded: Cell::new(false),
            backfilling: RefCell::default(),
            embedded: RefCell::default(),
            this: this.clone(),
        })
    }
    /// Follow runtime changes: a new embedder is tried afresh and backfilled once: at once when the entries are loaded
    /// ([`Self::backfill_all`]), else by the first query or save.
    pub fn start(&self) {
        if self.unsubscribe.borrow().is_some() {
            return;
        }
        let this = self.this.clone();
        let subscription = self.embedders.on_change(Rc::new(move || {
            let Some(this) = this.upgrade() else { return };
            drop(this.failed_embedder.take());
            drop(this.backfilled_model.take());
            this.changed();
            if this.entries_loaded.get() {
                this.schedule_backfill().detach();
            }
        }));
        *self.unsubscribe.borrow_mut() = Some(subscription);
    }
    /// Stop embedding: release every waiter, finish the step in flight, flush the cache.
    pub async fn stop(&self) {
        self.stopped.set(true);
        let subscription = self.unsubscribe.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
        self.release(self.embed_queue.take());
        self.idle().await;
        self.flush_cache().await;
    }
    /// Resolves once queued embedding has finished (tests, shutdown).
    pub async fn idle(&self) {
        loop {
            let backfilling = self.backfilling.borrow().clone();
            if backfilling.is_none() && self.embed_worker.borrow().is_none() {
                return;
            }
            if let Some(backfilling) = backfilling {
                backfilling.await;
            }
            let worker = self.embed_worker.borrow().clone();
            if let Some(worker) = worker {
                worker.await;
            }
        }
    }
    /// Every entry is tracked (the start has loaded them): attach cached vectors and embed the rest in the background, now and whenever the
    /// embedder changes, so similar entries, duplicates and the similarity graph fill without waiting for a search. Starts at once; resolves
    /// once the cached vectors are attached.
    pub fn backfill_all(&self) -> Promise<()> {
        self.entries_loaded.set(true);
        self.schedule_backfill()
    }

    /// Queue a cache load and a backfill behind the one in flight (never two at once).
    fn schedule_backfill(&self) -> Promise<()> {
        let Some(this) = self.this.upgrade() else { return Promise::resolved(()) };
        let before = self.backfilling.borrow().clone();
        let done = Deferred::new();
        let tracked = done.promise();
        *self.backfilling.borrow_mut() = Some(tracked.clone());
        let run = tracked.clone();
        rt::spawn(async move {
            if let Some(before) = before {
                before.await;
            }
            rt::promise::after_microtasks(1).await;
            if !this.stopped.get() {
                this.load_cached().await;
                this.backfill();
            }
            this.backfilling.borrow_mut().take_if(|current| current.ptr_eq(&run));
            done.resolve(());
        })
        .detach();
        tracked
    }

    fn changed(&self) {
        self.changes.set(self.changes.get() + 1);
    }

    async fn flush_cache(&self) {
        let cache = self.cache.borrow().clone();
        if let Some(cache) = cache {
            let _ = cache.flush().await;
        }
    }

    // Entries
    /// Track an entry's text. Unchanged header and body keep its vectors; otherwise it is re-chunked and its vectors are dropped until it is
    /// embedded again (from the cache when the key is there). Does not embed: see [`Self::embed_for_save`], [`Self::backfill`].
    pub fn set_entry(&self, id: &str, entry: VectorEntryText) {
        let header = embedding_header(&entry);
        let existing = self.docs.borrow().get(id).cloned();
        if let Some(existing) = existing {
            if existing.header == header && existing.body == entry.body {
                return;
            }
            if existing.vectors.borrow().is_some() {
                self.changed();
            }
        }
        let doc = Rc::new(VectorDoc {
            id: id.to_owned(),
            key: vector_cache_key(&header, &entry.body),
            header,
            spans: chunk_body(&entry.body),
            body: entry.body,
            vectors: RefCell::new(None),
        });
        self.docs.borrow_mut().insert(id.to_owned(), doc.clone());
        let cache = self.cache.borrow().clone();
        if let Some(embedder) = self.usable_embedder()
            && let Some(cache) = cache
            && cache_matches(&cache, &*embedder)
        {
            self.attach_cached(&doc, &cache, &*embedder);
        }
    }
    /// Stop tracking an entry.
    pub fn remove_entry(&self, id: &str) {
        let removed = self.docs.borrow_mut().shift_remove(id);
        if removed.is_some_and(|doc| doc.vectors.borrow().is_some()) {
            self.changed();
        }
    }
    /// The entry's chunk count (0 when unknown).
    pub fn chunk_count(&self, id: &str) -> usize {
        self.docs.borrow().get(id).map_or(0, |doc| doc.spans.len())
    }
    /// Attach cached vectors to every entry now (reading the cache does not load the model).
    pub async fn load_cached(&self) {
        let Some(embedder) = self.usable_embedder().filter(|_| !self.stopped.get()) else { return };
        match self.cache_for(&embedder).await {
            Ok(Some(cache)) if self.is_current(&embedder, &cache) => {
                for doc in self.all_docs() {
                    self.attach_cached(&doc, &cache, &*embedder);
                }
            }
            Ok(_) => {}
            Err(error) => self.logger.warn(&format!("knowledge: the embedding cache could not be read ({})", error.message())),
        }
    }
    /// Embed these entries first. Resolves when (up to [`SYNC_EMBED_CHUNKS`] chunks in total, and for at most [`SYNC_EMBED_WAIT_MS`], so a
    /// save stays fast) they are embedded; the rest is embedded in the background.
    pub async fn embed_for_save(&self, ids: &[String]) {
        let mut now = Vec::new();
        let mut later = Vec::new();
        let mut chunks = 0;
        for id in ids {
            let spans = self.chunk_count(id);
            if chunks + spans <= SYNC_EMBED_CHUNKS {
                chunks += spans;
                now.push(id.clone());
            } else {
                later.push(id.clone());
            }
        }
        let waiting = self.request_embeddings(now, true);
        self.request_embeddings(later, false).detach();
        rt::time::timeout(SYNC_EMBED_WAIT_MS, waiting).await;
    }
    /// Embed every entry still missing vectors, in the background (once per model; see [`Self::backfill_all`]; queries ask again).
    pub fn backfill(&self) {
        let Some(embedder) = self.usable_embedder().filter(|_| !self.stopped.get()) else { return };
        let model = embedder.model_id();
        if self.backfilled_model.borrow().as_deref() == Some(model) {
            return;
        }
        *self.backfilled_model.borrow_mut() = Some(model.to_owned());
        let missing = self.all_docs().iter().filter(|doc| doc.rows_of(model).is_none()).map(|doc| doc.id.clone()).collect();
        let embedded = self.request_embeddings(missing, false);
        let Some(this) = self.this.upgrade() else { return };
        rt::spawn(async move {
            embedded.await;
            this.retain().await;
        })
        .detach();
    }
    /// Drop cached rows no entry uses any more (after deletes and the backfill).
    pub async fn retain(&self) {
        let cache = self.cache.borrow().clone();
        let Some(cache) = cache.filter(|_| !self.stopped.get()) else { return };
        let live: HashSet<String> = self.all_docs().iter().map(|doc| doc.key.clone()).collect();
        let _ = cache.retain(live).await;
    }

    fn all_docs(&self) -> Vec<Rc<VectorDoc>> {
        self.docs.borrow().values().cloned().collect()
    }

    // Embedding

    fn usable_embedder(&self) -> Option<Rc<dyn KnowledgeEmbedder>> {
        let embedder = self.embedders.current()?;
        let failed = self.failed_embedder.borrow().as_ref().is_some_and(|failed| Rc::ptr_eq(failed, &embedder));
        (!failed).then_some(embedder)
    }

    fn embedder_failed(&self, embedder: &Rc<dyn KnowledgeEmbedder>, error: &Error) {
        let known = self.failed_embedder.borrow().as_ref().is_some_and(|failed| Rc::ptr_eq(failed, embedder));
        if !known {
            self.logger.warn(&format!("knowledge: embeddings are unavailable, searching by text only ({})", error.message()));
            self.changed();
        }
        let replaced = self.failed_embedder.replace(Some(embedder.clone()));
        drop(replaced);
    }

    fn is_usable(&self, embedder: &Rc<dyn KnowledgeEmbedder>) -> bool {
        self.usable_embedder().is_some_and(|usable| Rc::ptr_eq(&usable, embedder))
    }

    /// The embedder is still the one to use, and `cache` is its open cache: its vectors may be read, put and flushed.
    fn is_current(&self, embedder: &Rc<dyn KnowledgeEmbedder>, cache: &Rc<VectorCache>) -> bool {
        !self.stopped.get()
            && self.is_usable(embedder)
            && self.cache.borrow().as_ref().is_some_and(|open| Rc::ptr_eq(open, cache))
            && cache_matches(cache, &**embedder)
    }

    /// The open cache of `embedder`'s model (opened when needed, one at a time; the cache directory holds one model's vectors). `None` once
    /// `embedder` is no longer the one to use: a cache opened for an older model is never handed out for a newer one.
    async fn cache_for(&self, embedder: &Rc<dyn KnowledgeEmbedder>) -> Result<Option<Rc<VectorCache>>> {
        loop {
            if self.stopped.get() || !self.is_usable(embedder) {
                return Ok(None);
            }
            let open = self.cache.borrow().clone();
            if let Some(cache) = open.filter(|cache| cache_matches(cache, &**embedder)) {
                return Ok(Some(cache));
            }
            let opening = self.cache_opening.borrow().as_ref().map(|opening| (Rc::ptr_eq(&opening.embedder, embedder), opening.done.clone()));
            if let Some((same, done)) = opening {
                // Another model's cache is being opened: wait for it, then look again.
                let opened = done.await;
                if same {
                    opened?;
                }
                continue;
            }
            let Some(this) = self.this.upgrade() else { return Ok(None) };
            let opened = Deferred::new();
            let done = opened.promise();
            *self.cache_opening.borrow_mut() = Some(CacheOpening { embedder: embedder.clone(), done: done.clone() });
            let embedder = embedder.clone();
            rt::spawn(async move {
                this.flush_cache().await;
                let cache = VectorCache::open(VectorCacheOptions {
                    dir: this.index_dir.clone(),
                    model_id: embedder.model_id().to_owned(),
                    dimensions: embedder.dimensions(),
                    chunker: CHUNKER_VERSION.to_owned(),
                    input: EMBEDDING_INPUT_VERSION.to_owned(),
                    logger: Some(this.logger.clone()),
                })
                .await;
                if let Ok(cache) = &cache {
                    *this.cache.borrow_mut() = Some(cache.clone());
                }
                this.cache_opening.borrow_mut().take_if(|opening| opening.done.ptr_eq(&done));
                opened.resolve(cache);
            })
            .detach();
        }
    }

    fn attach_cached(&self, doc: &VectorDoc, cache: &VectorCache, embedder: &dyn KnowledgeEmbedder) -> bool {
        if doc.rows_of(embedder.model_id()).is_some() {
            return true;
        }
        let Some(cached) = cache.get(&doc.key).filter(|cached| cached.len() == doc.spans.len() * embedder.dimensions()) else { return false };
        self.set_vectors(doc, cached, embedder.model_id());
        true
    }

    fn set_vectors(&self, doc: &VectorDoc, rows: Rc<[f32]>, model: &str) {
        *doc.vectors.borrow_mut() = Some(DocVectors { rows, model: model.to_owned(), mean: None });
        self.changed();
    }

    /// Queue entries for embedding (front of the queue when `priority`); resolves when they are done or skipped.
    fn request_embeddings(&self, ids: Vec<String>, priority: bool) -> Promise<()> {
        if self.stopped.get() || self.usable_embedder().is_none() || ids.is_empty() {
            return Promise::resolved(());
        }
        let mut waits = Vec::with_capacity(ids.len());
        for id in &ids {
            let wait = Deferred::new();
            waits.push(wait.promise());
            self.embed_waiters.borrow_mut().entry(id.clone()).or_default().push(wait);
        }
        {
            let mut queue = self.embed_queue.borrow_mut();
            if priority {
                for id in &ids {
                    if let Some(at) = queue.iter().position(|queued| queued == id) {
                        queue.remove(at);
                    }
                }
                queue.splice(0..0, ids);
            } else {
                let queued: HashSet<String> = queue.iter().cloned().collect();
                queue.extend(ids.into_iter().filter(|id| !queued.contains(id)));
            }
        }
        self.kick_embed_worker();
        rt::spawn(async move {
            for wait in waits {
                wait.await;
            }
        })
    }

    fn kick_embed_worker(&self) {
        if self.embed_worker.borrow().is_some() || self.embed_queue.borrow().is_empty() {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        let done = Deferred::new();
        *self.embed_worker.borrow_mut() = Some(done.promise());
        rt::spawn(async move {
            this.run_embed_worker().await;
            drop(this.embed_worker.take());
            // Entries queued while the worker was finishing get a new run.
            this.kick_embed_worker();
            done.resolve(());
        })
        .detach();
    }

    fn release(&self, ids: Vec<String>) {
        for id in ids {
            let waiting = self.embed_waiters.borrow_mut().remove(&id);
            for wait in waiting.into_iter().flatten() {
                wait.resolve(());
            }
        }
    }

    fn next_batch(&self) -> Vec<String> {
        let mut queue = self.embed_queue.borrow_mut();
        let count = queue.len().min(EMBED_BATCH_DOCS);
        queue.drain(..count).collect()
    }

    async fn run_embed_worker(&self) {
        let mut since_flush = 0;
        loop {
            let ids = self.next_batch();
            if ids.is_empty() {
                break;
            }
            let Some(embedder) = self.usable_embedder() else {
                self.release(ids);
                self.release(self.embed_queue.take());
                break;
            };
            let embedded = self.embed_batch(&ids, &embedder, &mut since_flush).await;
            if let Err(error) = &embedded {
                // A replaced embedder (released by its source) failing is no news about the current one.
                if self.embedders.current().is_some_and(|current| Rc::ptr_eq(&current, &embedder)) {
                    self.embedder_failed(&embedder, error);
                }
            }
            self.release(ids);
            if matches!(embedded, Ok(BatchEnd::Stopped)) {
                return;
            }
        }
        if since_flush > 0 {
            self.flush_cache().await;
        }
    }

    async fn embed_batch(&self, ids: &[String], embedder: &Rc<dyn KnowledgeEmbedder>, since_flush: &mut usize) -> Result<BatchEnd> {
        // As in JS, the model is never called on the caller's stack: a query asked for right after the backfill it started goes first.
        rt::promise::after_microtasks(1).await;
        let cache = self.cache_for(embedder).await?;
        // The embedder changed meanwhile: drop the batch (the new embedder's backfill embeds it).
        let Some(cache) = cache.filter(|cache| self.is_current(embedder, cache)) else { return Ok(BatchEnd::Next) };
        let mut todo = Vec::new();
        for id in ids {
            let doc = self.docs.borrow().get(id).cloned();
            if let Some(doc) = doc
                && !self.attach_cached(&doc, &cache, &**embedder)
            {
                todo.push(doc);
            }
        }
        if todo.is_empty() {
            return Ok(BatchEnd::Next);
        }
        let texts: Vec<String> = todo
            .iter()
            .flat_map(|doc| doc.spans.iter().map(|span| embedding_passage(&doc.header, &str16::slice(&doc.body, span.start as i64, span.end as i64))))
            .collect();
        let mut vectors: Vec<Rc<[f32]>> = Vec::with_capacity(texts.len());
        for call in texts.chunks(EMBED_CALL_CHUNKS) {
            if self.stopped.get() {
                return Ok(BatchEnd::Stopped); // `stop()` already released every waiter and flushes the cache
            }
            vectors.extend(embedder.embed(call, KnowledgeEmbedKind::Passage).await?);
        }
        let dimensions = embedder.dimensions();
        let mut vectors = vectors.into_iter();
        for doc in &todo {
            let mut rows = Vec::with_capacity(doc.spans.len() * dimensions);
            for _ in &doc.spans {
                let Some(vector) = vectors.next().filter(|vector| vector.len() == dimensions) else { return Err(wrong_size()) };
                rows.extend_from_slice(&vector);
            }
            // A batch embedded by a model that is no longer current is dropped, never filed or attached (the new model's backfill embeds it
            // again).
            if !self.is_current(embedder, &cache) {
                break;
            }
            let rows: Rc<[f32]> = rows.into();
            // The entry may have been edited meanwhile; only a still-current doc takes the rows.
            let current = self.docs.borrow().get(&doc.id).is_some_and(|now| Rc::ptr_eq(now, doc));
            if current {
                self.set_vectors(doc, rows.clone(), embedder.model_id());
            }
            cache.put(&doc.key, rows).await?;
        }
        *since_flush += todo.len();
        if *since_flush >= FLUSH_EVERY && self.is_current(embedder, &cache) {
            cache.flush().await?;
            *since_flush = 0;
        }
        Ok(BatchEnd::Next)
    }
}
/// How [`InProcessVectorIndex::embed_batch`] ended.
enum BatchEnd {
    Next,
    /// The index was stopped: the worker ends here.
    Stopped,
}

fn wrong_size() -> Error {
    Error::new("the model returned a vector of the wrong size")
}

fn cache_matches(cache: &VectorCache, embedder: &dyn KnowledgeEmbedder) -> bool {
    cache.model_id() == embedder.model_id() && cache.dimensions() == embedder.dimensions()
}

/// The L2-normalized mean of `rows` (row after row of `dims` floats).
fn mean_vector(rows: &[f32], dims: usize) -> Rc<[f32]> {
    let mut mean = vec![0.0_f32; dims];
    for row in rows.chunks_exact(dims.max(1)) {
        for (sum, value) in mean.iter_mut().zip(row) {
            *sum += value;
        }
    }
    let norm = mean.iter().map(|value| f64::from(*value) * f64::from(*value)).sum::<f64>().sqrt();
    let norm = if norm == 0.0 || norm.is_nan() { 1.0 } else { norm };
    mean.into_iter().map(|value| (f64::from(value) / norm) as f32).collect()
}

#[async_trait(?Send)]
impl KnowledgeVectorIndex for InProcessVectorIndex {
    fn model_id(&self) -> Option<String> {
        self.usable_embedder().map(|embedder| embedder.model_id().to_owned())
    }
    fn thresholds(&self) -> Option<KnowledgeVectorThresholds> {
        self.usable_embedder().map(|embedder| embedder.thresholds())
    }
    /// Never fails: a failing model is logged once and answers `None` from then on.
    async fn embed_query(&self, text: &str) -> Result<Option<Rc<[f32]>>> {
        let Some(embedder) = self.usable_embedder() else { return Ok(None) };
        self.backfill();
        let embedded = embedder.embed(&[text.to_owned()], KnowledgeEmbedKind::Query).await;
        let vector = embedded.and_then(|vectors| {
            vectors.into_iter().next().filter(|vector| vector.len() == embedder.dimensions()).ok_or_else(wrong_size)
        });
        match vector {
            Ok(vector) => Ok(Some(vector)),
            Err(error) => {
                self.embedder_failed(&embedder, &error);
                Ok(None)
            }
        }
    }
    fn search(&self, query: &[f32], accept: &dyn Fn(&str) -> bool, limit: usize, minimum: Option<f64>) -> Vec<KnowledgeVectorHit> {
        let Some(embedder) = self.usable_embedder() else { return Vec::new() };
        let dims = embedder.dimensions();
        if limit == 0 || query.len() != dims {
            return Vec::new();
        }
        let model = embedder.model_id();
        let floor = minimum.unwrap_or_else(|| embedder.thresholds().minimum);
        let mut hits: Vec<(KnowledgeVectorHit, Option<(Vec<f64>, Rc<VectorDoc>)>)> = Vec::new();
        for doc in self.all_docs() {
            let Some(rows) = doc.rows_of(model) else { continue };
            if !accept(&doc.id) {
                continue;
            }
            let mut best = f64::NEG_INFINITY;
            let mut best_row = 0;
            let mut scores = Vec::with_capacity(doc.spans.len());
            for (row, values) in rows.chunks_exact(dims.max(1)).enumerate() {
                let mut dot = 0.0;
                for (a, b) in query.iter().zip(values) {
                    dot += f64::from(*a) * f64::from(*b);
                }
                scores.push(dot);
                if dot > best {
                    best = dot;
                    best_row = row;
                }
            }
            if best < floor {
                continue;
            }
            let span = doc.spans.get(best_row).copied().unwrap_or_else(|| TextSpan { start: 0, end: str16::len(&doc.body) });
            let hit = KnowledgeVectorHit { entry_id: doc.id.clone(), score: best, chunk: best_row, chunks: doc.spans.len(), span, chunk_scores: None };
            let all = (scores.len() == doc.spans.len() && scores.len() > 1).then_some((scores, doc));
            hits.push((hit, all));
        }
        sort::sort_by(&mut hits, |(a, _), (b, _)| match b.score.partial_cmp(&a.score) {
            None | Some(std::cmp::Ordering::Equal) => str16::compare(&a.entry_id, &b.entry_id),
            Some(order) => order,
        });
        hits.truncate(limit);
        let kept = hits.into_iter().map(|(mut hit, all)| {
            hit.chunk_scores = all.map(|(scores, doc)| scores.iter().zip(&doc.spans).map(|(score, span)| KnowledgeChunkScore { score: *score, span: *span }).collect());
            hit
        });
        kept.collect()
    }
    /// The cached mean vector.
    fn entry_vector(&self, entry_id: &str) -> Option<Rc<[f32]>> {
        let model = self.model_id()?;
        let doc = self.docs.borrow().get(entry_id).cloned()?;
        let mut vectors = doc.vectors.borrow_mut();
        let vectors = vectors.as_mut().filter(|vectors| vectors.model == model)?;
        let dims = vectors.rows.len() / doc.spans.len().max(1);
        Some(vectors.mean.get_or_insert_with(|| mean_vector(&vectors.rows, dims)).clone())
    }
    fn embedded_ids(&self) -> Rc<[String]> {
        let Some(model) = self.model_id() else { return Rc::default() };
        let generation = self.generation();
        if let Some((at, of, ids)) = &*self.embedded.borrow()
            && *at == generation
            && *of == model
        {
            return ids.clone();
        }
        let ids: Rc<[String]> = self.all_docs().iter().filter(|doc| doc.rows_of(&model).is_some()).map(|doc| doc.id.clone()).collect();
        *self.embedded.borrow_mut() = Some((generation, model, ids.clone()));
        ids
    }
    fn generation(&self) -> i64 {
        self.changes.get()
    }
}
