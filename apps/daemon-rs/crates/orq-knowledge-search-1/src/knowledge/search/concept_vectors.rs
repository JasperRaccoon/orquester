//! Port of apps/daemon/src/knowledge/search/concept-vectors.ts
use indexmap::IndexMap;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder, KnowledgeEmbedderSource};
use orq_knowledge_transfer_1::knowledge::search::vector_cache::{VectorCache, VectorCacheOptions};
use rt::events::{Emitter, Subscription};
use rt::promise::{after_microtasks, tick};
use rt::{Error, LocalBoxFuture, Promise, Result, str16};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

/// `VectorCache` `chunker` of concept vectors: one vector per concept text.
pub const CONCEPT_VECTORS_CHUNKER: &str = "concept-1";
/// `VectorCache` `input`: what [`concept_embedding_text`] builds (bump when it changes).
pub const CONCEPT_EMBEDDING_INPUT_VERSION: &str = "concept-text-1";
/// Concept texts per model call (≤ 16). The embedder runs one call at a time and is shared with query embedding, so a
/// search waits behind at most one such call.
pub const CONCEPT_EMBED_BATCH: usize = 16;

/// The injected `pause` of the concept modules, awaited between batches or rows; one turn of the event loop where none is given.
pub type ConceptPause = Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>;
/// Concept id → L2-normalized vector, shared.
pub type ConceptVectorMap = Rc<IndexMap<String, Rc<[f32]>>>;

/// Awaits the injected `pause`, else one turn of the event loop.
pub(crate) async fn pause_with(pause: Option<&ConceptPause>) {
    match pause {
        Some(pause) => pause().await,
        None => tick().await,
    }
}

/// Rows of concept comparisons between two pauses.
pub(crate) const PAUSE_EVERY_ROWS: usize = 16;

/// The dot product of two vectors: the cosine, both being L2-normalized. As in TS, NaN when `b` is the shorter one.
pub fn dot(a: &[f32], b: &[f32]) -> f64 {
    if b.len() < a.len() {
        return f64::NAN;
    }
    a.iter().zip(b).fold(0.0, |sum, (x, y)| sum + f64::from(*x) * f64::from(*y))
}

/// What a concept's vector is computed from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptText {
    pub id: String,
    pub r#type: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub description: Option<String>,
}

/// `"<type>: <name>. <aliases>. <description>"` (empty parts left out), embedded as a passage.
pub fn concept_embedding_text(concept: &ConceptText) -> String {
    let aliases: Vec<&str> = concept.aliases.iter().map(|alias| str16::trim(alias)).filter(|alias| !alias.is_empty()).collect();
    let parts = [
        format!("{}: {}", concept.r#type, str16::trim(&concept.name)),
        aliases.join(", "),
        concept.description.as_deref().map(str16::trim).unwrap_or_default().to_owned(),
    ];
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(". ")
}

/// The cache key of a concept text (sha256 hex): the same text is embedded once.
pub fn concept_vector_key(text: &str) -> String {
    rt::crypto::sha256_hex(text)
}

/// Every concept's vector from one model (L2-normalized: a dot product is the cosine). Two sets are the same computation when they are the same `Rc`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptVectorSet {
    pub model_id: String,
    pub vectors: ConceptVectorMap,
}

/// Options of [`ConceptVectors::new`].
#[derive(Clone)]
pub struct ConceptVectorsOptions {
    pub embedders: Rc<dyn KnowledgeEmbedderSource>,
    /// `<knowledge_index_dir>/concepts`: its own directory, since a `VectorCache` removes stray vector files in its dir.
    pub dir: String,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
    /// Waits between batches.
    pub pause: Option<ConceptPause>,
}

/// Concept vectors: every concept of the graph embedded with the active embedder, in the background: small batches with
/// a turn of the event loop between them, never awaited by a load or a search, and cached on disk by text hash, so a graph reload only embeds new or
/// changed concepts. A newer graph or another model restarts the computation; a set is published ([`Self::current`], [`Self::on_computed`]) only once
/// every concept has its vector.
pub struct ConceptVectors {
    embedders: Rc<dyn KnowledgeEmbedderSource>,
    dir: String,
    logger: Rc<dyn KnowledgeLogger>,
    pause: Option<ConceptPause>,
    concepts: RefCell<Option<Rc<[ConceptText]>>>,
    set: RefCell<Option<Rc<ConceptVectorSet>>>,
    cache: RefCell<Option<Rc<VectorCache>>>,
    dirty: Cell<bool>,
    running: RefCell<Option<Promise<()>>>,
    stopped: Cell<bool>,
    unsubscribe: RefCell<Option<Subscription>>,
    listeners: Emitter<()>,
    this: Weak<Self>,
}

/// A concept text the cache has no vector for.
struct MissingText {
    text: String,
    ids: Vec<String>,
}

impl ConceptVectors {
    pub fn new(options: ConceptVectorsOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            embedders: options.embedders,
            dir: options.dir,
            logger: options.logger.unwrap_or_else(rt::console::console),
            pause: options.pause,
            concepts: RefCell::default(),
            set: RefCell::default(),
            cache: RefCell::default(),
            dirty: Cell::new(false),
            running: RefCell::default(),
            stopped: Cell::new(false),
            unsubscribe: RefCell::default(),
            listeners: Emitter::new(),
            this: this.clone(),
        })
    }
    /// Follow embedder changes (a new model recomputes every vector).
    pub fn start(&self) {
        if self.unsubscribe.borrow().is_some() || self.stopped.get() {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        // Holds this alive until `stop`.
        let subscription = self.embedders.on_change(Rc::new(move || {
            let known = this.concepts.borrow().is_some();
            if known {
                this.schedule();
            }
        }));
        *self.unsubscribe.borrow_mut() = Some(subscription);
    }
    /// Stop computing (the batch in flight finishes) and flush the cache.
    pub async fn stop(&self) {
        self.stopped.set(true);
        let subscription = self.unsubscribe.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
        self.idle().await;
        let cache = self.cache.borrow().clone();
        if let Some(cache) = cache {
            let _ = cache.flush().await;
        }
    }
    /// The graph's concepts changed (a load): compute their vectors in the background.
    pub fn update(&self, concepts: Vec<ConceptText>) {
        *self.concepts.borrow_mut() = Some(concepts.into());
        self.schedule();
    }
    /// The vectors of the latest complete computation, when they come from the current embedder's model; else `None`.
    pub fn current(&self) -> Option<Rc<ConceptVectorSet>> {
        let set = self.set.borrow().clone()?;
        let embedder = self.embedders.current()?;
        (set.model_id == embedder.model_id()).then_some(set)
    }
    /// Called after each complete computation.
    pub fn on_computed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.listeners.on(move |()| listener())
    }
    /// Resolves once no computation is running or queued (tests, shutdown).
    pub async fn idle(&self) {
        loop {
            let running = self.running.borrow().clone();
            let Some(running) = running else { return };
            running.await;
        }
    }

    fn schedule(&self) {
        if self.stopped.get() {
            return;
        }
        self.dirty.set(true);
        if self.running.borrow().is_some() {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        let run = rt::spawn(async move {
            while this.dirty.get() && !this.stopped.get() {
                this.dirty.set(false);
                if let Err(error) = this.compute().await {
                    this.logger.warn(&format!("knowledge: computing concept vectors failed ({})", error.message()));
                }
            }
            this.running.take();
        });
        // One that settled at once (nothing to compute with) has cleared `running` already.
        if !run.is_settled() {
            *self.running.borrow_mut() = Some(run);
        }
    }

    /// The open cache of the embedder's model (another model's cache is flushed and replaced).
    async fn cache_for(&self, embedder: &Rc<dyn KnowledgeEmbedder>) -> Rc<VectorCache> {
        let open = self.cache.borrow().clone();
        if let Some(cache) = open {
            if cache.model_id() == embedder.model_id() && cache.dimensions() == embedder.dimensions() {
                return cache;
            }
            let _ = cache.flush().await;
        }
        self.cache.take();
        let cache = VectorCache::open(VectorCacheOptions {
            dir: self.dir.clone(),
            model_id: embedder.model_id().to_owned(),
            dimensions: embedder.dimensions(),
            chunker: CONCEPT_VECTORS_CHUNKER.to_owned(),
            input: CONCEPT_EMBEDDING_INPUT_VERSION.to_owned(),
            logger: Some(self.logger.clone()),
        })
        .await;
        *self.cache.borrow_mut() = Some(cache.clone());
        cache
    }

    fn is_current(&self, embedder: &Rc<dyn KnowledgeEmbedder>) -> bool {
        self.embedders.current().is_some_and(|current| Rc::ptr_eq(&current, embedder))
    }

    async fn compute(&self) -> Result<()> {
        let embedder = self.embedders.current();
        let concepts = self.concepts.borrow().clone();
        let (Some(embedder), Some(concepts)) = (embedder, concepts) else { return Ok(()) };
        // What follows never runs inside the caller of `update`, even with everything cached.
        after_microtasks(1).await;
        let cache = self.cache_for(&embedder).await;
        let mut vectors: IndexMap<String, Rc<[f32]>> = IndexMap::new();
        // By cache key: concepts sharing a text are embedded once.
        let mut missing: IndexMap<String, MissingText> = IndexMap::new();
        let mut live = HashSet::new();
        for concept in concepts.iter() {
            let text = concept_embedding_text(concept);
            let key = concept_vector_key(&text);
            live.insert(key.clone());
            match cache.get(&key).filter(|cached| cached.len() == embedder.dimensions()) {
                Some(cached) => {
                    vectors.insert(concept.id.clone(), cached);
                }
                None => missing.entry(key).or_insert_with(|| MissingText { text, ids: Vec::new() }).ids.push(concept.id.clone()),
            }
        }
        let embedded = self.embed_missing(&embedder, &cache, missing, &mut vectors).await;
        let _ = cache.flush().await;
        if !embedded? || self.stopped.get() || !self.is_current(&embedder) {
            return Ok(());
        }
        let _ = cache.retain(live).await;
        *self.set.borrow_mut() = Some(Rc::new(ConceptVectorSet { model_id: embedder.model_id().to_owned(), vectors: Rc::new(vectors) }));
        self.listeners.emit(&());
        Ok(())
    }

    /// Embeds what the cache lacks, batch by batch; false when a newer graph, another model or a stop made it moot.
    async fn embed_missing(
        &self,
        embedder: &Rc<dyn KnowledgeEmbedder>,
        cache: &VectorCache,
        missing: IndexMap<String, MissingText>,
        vectors: &mut IndexMap<String, Rc<[f32]>>,
    ) -> Result<bool> {
        let todo: Vec<(String, MissingText)> = missing.into_iter().collect();
        for (index, batch) in todo.chunks(CONCEPT_EMBED_BATCH).enumerate() {
            // A newer graph, another model or a stop: this computation is moot (the cache keeps its progress).
            if self.stopped.get() || self.dirty.get() || !self.is_current(embedder) {
                return Ok(false);
            }
            if index > 0 {
                pause_with(self.pause.as_ref()).await;
            }
            let texts: Vec<String> = batch.iter().map(|(_, item)| item.text.clone()).collect();
            let out = embedder.embed(&texts, KnowledgeEmbedKind::Passage).await?;
            for (i, (key, item)) in batch.iter().enumerate() {
                let Some(vector) = out.get(i).filter(|vector| vector.len() == embedder.dimensions()) else {
                    return Err(Error::new("the model returned a vector of the wrong size"));
                };
                cache.put(key, vector.clone()).await?;
                for id in &item.ids {
                    vectors.insert(id.clone(), vector.clone());
                }
            }
        }
        Ok(true)
    }
}
