//! Port of apps/daemon/src/knowledge/search/concept-vectors.ts
use indexmap::IndexMap;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedderSource;
use rt::LocalBoxFuture;
use rt::events::Subscription;
use std::rc::{Rc, Weak};

/// `VectorCache` `chunker` of concept vectors: one vector per concept text.
pub const CONCEPT_VECTORS_CHUNKER: &str = "concept-1";
/// `VectorCache` `input`: what [`concept_embedding_text`] builds (bump when it changes).
pub const CONCEPT_EMBEDDING_INPUT_VERSION: &str = "concept-text-1";
/// Concept texts per model call (phase 2 spec, "Performance": ≤ 16). The embedder runs one call at a time and is shared with query embedding, so a
/// search waits behind at most one such call.
pub const CONCEPT_EMBED_BATCH: usize = 16;

/// The injected `pause` of the concept modules, awaited between batches or rows; one turn of the event loop where none is given.
pub type ConceptPause = Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>;
/// Concept id → L2-normalized vector, shared.
pub type ConceptVectorMap = Rc<IndexMap<String, Rc<[f32]>>>;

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
    todo!()
}

/// The cache key of a concept text (sha256 hex): the same text is embedded once.
pub fn concept_vector_key(text: &str) -> String {
    todo!()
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

/// Concept vectors (phase 2 spec, "Concept vectors"): every concept of the graph embedded with the active embedder, in the background: small batches with
/// a turn of the event loop between them, never awaited by a load or a search, and cached on disk by text hash, so a graph reload only embeds new or
/// changed concepts. A newer graph or another model restarts the computation; a set is published ([`Self::current`], [`Self::on_computed`]) only once
/// every concept has its vector.
pub struct ConceptVectors {
    embedders: Rc<dyn KnowledgeEmbedderSource>,
    dir: String,
    logger: Rc<dyn KnowledgeLogger>,
    pause: Option<ConceptPause>,
    this: Weak<Self>,
}
impl ConceptVectors {
    pub fn new(options: ConceptVectorsOptions) -> Rc<Self> {
        todo!()
    }
    /// Follow embedder changes (a new model recomputes every vector).
    pub fn start(&self) {
        todo!()
    }
    /// Stop computing (the batch in flight finishes) and flush the cache.
    pub async fn stop(&self) {
        todo!()
    }
    /// The graph's concepts changed (a load): compute their vectors in the background.
    pub fn update(&self, concepts: Vec<ConceptText>) {
        todo!()
    }
    /// The vectors of the latest complete computation, when they come from the current embedder's model; else `None`.
    pub fn current(&self) -> Option<Rc<ConceptVectorSet>> {
        todo!()
    }
    /// Called after each complete computation.
    pub fn on_computed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// Resolves once no computation is running or queued (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }
}
