//! Port of apps/daemon/src/knowledge/search/embedder.ts
use async_trait::async_trait;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRuntimePort, KnowledgeVectorThresholds};
use rt::Result;
use rt::console::Logger;
use rt::events::Subscription;
use std::rc::{Rc, Weak};

rt::string_enum! {
    /// What a text is embedded as. Asymmetric models (the e5 family) prefix them differently ("query: " / "passage: "); symmetric ones
    /// ignore it.
    #[derive(Default)]
    pub enum KnowledgeEmbedKind {
        Query = "query",
        /// TS's default `kind`.
        #[default]
        Passage = "passage",
    }
}

/// Sentence embeddings, local and on CPU. Vectors are L2-normalized, so a dot product is the cosine similarity. Tests inject a fake. Two
/// are the same embedder when they are the same `Rc` (`Rc::ptr_eq`).
#[async_trait(?Send)]
pub trait KnowledgeEmbedder {
    /// Cache key: vectors from another model are never mixed in.
    fn model_id(&self) -> &str;
    fn dimensions(&self) -> usize;
    fn thresholds(&self) -> KnowledgeVectorThresholds;
    /// One vector per text, in order.
    async fn embed(&self, texts: &[String], kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>>;
}

/// all-MiniLM-L6-v2's cut-offs (the model shipped before the retrieval spec).
pub const MINILM_THRESHOLDS: KnowledgeVectorThresholds = KnowledgeVectorThresholds { minimum: 0.25, good: 0.4, strong: 0.55, duplicate: 0.92 };

/// The embedder to use right now.
#[async_trait(?Send)]
pub trait KnowledgeEmbedderSource {
    /// `None` while the runtime is not installed. The same `Rc` until the embedder is replaced.
    fn current(&self) -> Option<Rc<dyn KnowledgeEmbedder>>;
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
    /// TS `KnowledgeEmbedderSource & { dispose?(): Promise<void> }` (the service's factory): nothing to do for a source without it.
    async fn dispose(&self) {}
}

/// Options of [`OnnxSentenceEmbedder::new`].
#[derive(Clone, Default)]
pub struct OnnxEmbedderOptions {
    /// transformers.js-style `localModelPath`: the model lives in `<model_dir>/<model_id>/`.
    pub model_dir: String,
    /// e.g. "Xenova/multilingual-e5-small".
    pub model_id: String,
    pub dimensions: usize,
    /// Tokens per input, special tokens included (256 by default, at least 8; multilingual-e5-small: 512).
    pub max_tokens: Option<i64>,
    /// Put before every query text; none by default (a symmetric model).
    pub query_prefix: Option<String>,
    /// Put before every passage text; none by default.
    pub passage_prefix: Option<String>,
    /// The model's cut-offs ([`MINILM_THRESHOLDS`] by default).
    pub thresholds: Option<KnowledgeVectorThresholds>,
    /// ONNX intra-op threads (2 by default); small so search never starves the daemon.
    pub threads: Option<i64>,
    /// 16 by default.
    pub batch_size: Option<i64>,
    /// Where the truncation count goes (one line per `embed` call that truncated anything); `console` by default.
    pub logger: Option<Rc<dyn Logger>>,
}

/// A sentence-embedding transformer (multilingual-e5-small, or a BERT-style sentence-transformer) on ONNX Runtime with the ported
/// `@huggingface/tokenizers`: the kind's prefix, the tokenizer's own special tokens, truncation to `max_tokens` (counted and logged, never
/// silent), mean pooling over the attention mask, then L2 normalization. Nothing is loaded until the first `embed`; a failed load is
/// remembered (every later call fails at once) until a new instance is made.
pub struct OnnxSentenceEmbedder {
    pub model_id: String,
    pub dimensions: usize,
    pub thresholds: KnowledgeVectorThresholds,
    pub max_tokens: usize,
    /// `<model_dir>/<model_id>`.
    model_dir: String,
    query_prefix: String,
    passage_prefix: String,
    threads: usize,
    batch_size: usize,
    logger: Rc<dyn Logger>,
    this: Weak<Self>,
}
impl OnnxSentenceEmbedder {
    pub fn new(options: OnnxEmbedderOptions) -> Rc<Self> {
        todo!()
    }
    /// Load the model now (optional; `embed` loads on demand).
    pub async fn warm(&self) -> Result<()> {
        todo!()
    }
    /// Releases the session; every later `embed` fails.
    pub async fn dispose(&self) {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeEmbedder for OnnxSentenceEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }
    fn dimensions(&self) -> usize {
        self.dimensions
    }
    fn thresholds(&self) -> KnowledgeVectorThresholds {
        self.thresholds
    }
    /// One inference at a time per model: bounded CPU, predictable latency. A call that is dropped still runs.
    async fn embed(&self, texts: &[String], kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>> {
        todo!()
    }
}

/// TS `Pick<OnnxEmbedderOptions, "threads" | "batchSize" | "maxTokens" | "logger">`; the runtime's own `max_tokens` wins.
#[derive(Clone, Default)]
pub struct RuntimeEmbedderOptions {
    pub threads: Option<i64>,
    pub batch_size: Option<i64>,
    pub max_tokens: Option<i64>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// What [`runtime_embedder_source`] answers.
pub struct RuntimeEmbedderSource {
    runtime: Rc<dyn KnowledgeRuntimePort>,
    options: RuntimeEmbedderOptions,
}
#[async_trait(?Send)]
impl KnowledgeEmbedderSource for RuntimeEmbedderSource {
    /// Makes the embedder of the runtime as it is now, releasing the one before when it differs.
    fn current(&self) -> Option<Rc<dyn KnowledgeEmbedder>> {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    async fn dispose(&self) {
        todo!()
    }
}

/// The embedder for the installed runtime (`KnowledgeRuntime::embedding_*`), made lazily and replaced (the old one released) when the
/// runtime changes. `None` while none is installed or while the runtime lacks its model's files (`embedding_model_ready: Some(false)`, an
/// install from before a model change): search then runs on BM25 and the graph alone.
pub fn runtime_embedder_source(runtime: Rc<dyn KnowledgeRuntimePort>, options: RuntimeEmbedderOptions) -> Rc<RuntimeEmbedderSource> {
    todo!()
}
