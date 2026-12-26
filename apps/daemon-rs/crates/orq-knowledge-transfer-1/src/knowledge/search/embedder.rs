//! Port of apps/daemon/src/knowledge/search/embedder.ts
use async_trait::async_trait;
use indexmap::IndexMap;
use onnx::tokenizers::{EncodeOptions, Tokenizer};
use onnx::{GraphOptimizationLevel, InferenceSession, SessionOptions, Tensor};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRuntimePort, KnowledgeVectorThresholds};
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fs::read_file_to_string;
use rt::json::{self, Value};
use rt::path::join;
use rt::{Error, Promise, Result};
use std::cell::{Cell, RefCell};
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

const BARE: EncodeOptions<'static> = EncodeOptions { text_pair: None, add_special_tokens: false, return_token_type_ids: false };

/// How the model's tokenizer frames one sequence, read from the tokenizer itself (never BERT's ids): the special tokens its post-processor
/// puts before and after the text (XLM-R: `<s>` … `</s>`; BERT: `[CLS]` … `[SEP]`), and its padding token.
struct TokenFrame {
    before: Vec<i64>,
    after: Vec<i64>,
    pad: i64,
}

/// The tokenizer's [`TokenFrame`]: a probe word encoded with and without special tokens shows what the post-processor adds on each side; the
/// padding token is `tokenizer_config.json`'s `pad_token` (else the end token: padding is masked out anyway).
fn token_frame_of(tokenizer: &Tokenizer, config: &Value) -> Result<TokenFrame> {
    let framed = tokenizer.encode("a")?.ids;
    let bare = tokenizer.encode_with("a", &BARE)?.ids;
    let at = if bare.is_empty() { None } else { framed.windows(bare.len()).position(|ids| ids == bare) };
    let Some(at) = at else { return Err(Error::new("the tokenizer's special tokens could not be told apart from the text")) };
    let before = framed[..at].to_vec();
    let after = framed[at + bare.len()..].to_vec();
    let named = config.get("pad_token").and_then(token_name).and_then(|name| tokenizer.token_to_id(name));
    let pad = named.or(after.last().copied()).or(before.first().copied()).unwrap_or(0);
    Ok(TokenFrame { before, after, pad })
}

/// A `tokenizer_config.json` token: a plain string or an `AddedToken` object's `content`.
fn token_name(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value.get("content")?.as_str())
}

/// `bare` (text ids without special tokens) framed for the model in at most `max_tokens` ids: cut to fit, still closed with the model's own
/// end token(s), as the tokenizer's own truncation would. And whether it was cut.
fn frame_ids(frame: &TokenFrame, bare: &[i64], max_tokens: usize) -> (Vec<i64>, bool) {
    let room = max_tokens.saturating_sub(frame.before.len() + frame.after.len());
    let kept = &bare[..bare.len().min(room)];
    ([&frame.before, kept, &frame.after].concat(), bare.len() > room)
}

/// Mean pooling over the attention mask, then L2 normalization (the sentence-transformers and e5 recipe): `hidden` is the last hidden state,
/// rows × width × dims; row `r` has `lengths[r]` real tokens (the rest is padding).
fn mean_pool_normalized(hidden: &[f32], lengths: &[usize], width: usize, dims: usize) -> Result<Vec<Rc<[f32]>>> {
    let pooled = lengths.iter().enumerate().map(|(row, &length)| {
        let start = row * width * dims;
        let tokens = hidden.get(start..start + length * dims)?;
        let mut vector = vec![0.0_f32; dims];
        for token in tokens.chunks_exact(dims.max(1)) {
            for (sum, value) in vector.iter_mut().zip(token) {
                *sum += value;
            }
        }
        let mut norm = 0.0;
        for value in &mut vector {
            *value = (f64::from(*value) / length.max(1) as f64) as f32;
            norm += f64::from(*value) * f64::from(*value);
        }
        let norm = norm.sqrt();
        let norm = if norm == 0.0 || norm.is_nan() { 1.0 } else { norm };
        Some(vector.into_iter().map(|value| (f64::from(value) / norm) as f32).collect())
    });
    pooled.collect::<Option<_>>().ok_or_else(|| Error::new("the model's output is smaller than its input"))
}

struct Loaded {
    session: InferenceSession,
    tokenizer: Tokenizer,
    frame: TokenFrame,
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
    loading: RefCell<Option<Promise<Result<Rc<Loaded>>>>>,
    /// Settled once every inference asked for so far is done.
    queue: RefCell<Promise<()>>,
    disposed: Cell<bool>,
    this: Weak<Self>,
}
impl OnnxSentenceEmbedder {
    pub fn new(options: OnnxEmbedderOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            model_dir: join(&[&options.model_dir, &options.model_id]),
            model_id: options.model_id,
            dimensions: options.dimensions,
            max_tokens: options.max_tokens.unwrap_or(256).max(8) as usize,
            query_prefix: options.query_prefix.unwrap_or_default(),
            passage_prefix: options.passage_prefix.unwrap_or_default(),
            threads: options.threads.unwrap_or(2).max(1) as usize,
            batch_size: options.batch_size.unwrap_or(16).max(1) as usize,
            thresholds: options.thresholds.unwrap_or(MINILM_THRESHOLDS),
            logger: options.logger.unwrap_or_else(rt::console::console),
            loading: RefCell::default(),
            queue: RefCell::new(Promise::resolved(())),
            disposed: Cell::new(false),
            this: this.clone(),
        })
    }
    /// Load the model now (optional; `embed` loads on demand).
    pub async fn warm(&self) -> Result<()> {
        self.load().await.map(|_| ())
    }
    /// Releases the session; every later `embed` fails.
    pub async fn dispose(&self) {
        self.disposed.set(true);
        let loading = self.loading.take();
        let Some(loading) = loading else { return };
        if let Ok(loaded) = loading.await {
            let _ = loaded.session.release().await;
        }
    }

    /// The ONNX session over `onnx/model_quantized.onnx`.
    async fn open_session(&self) -> Result<InferenceSession> {
        let options = SessionOptions {
            execution_providers: vec!["cpu".to_owned()],
            intra_op_num_threads: Some(u16::try_from(self.threads).unwrap_or(u16::MAX)),
            inter_op_num_threads: Some(1),
            graph_optimization_level: Some(GraphOptimizationLevel::All),
            ..SessionOptions::default()
        };
        InferenceSession::create(join(&[&self.model_dir, "onnx", "model_quantized.onnx"]), options).await
    }

    fn load(&self) -> Promise<Result<Rc<Loaded>>> {
        let this = self.this.upgrade().filter(|this| !this.disposed.get());
        let Some(this) = this else { return Promise::resolved(Err(Error::new("the embedder was disposed"))) };
        let loading = self.loading.borrow().clone();
        loading.unwrap_or_else(|| {
            let loading = rt::spawn(async move {
                let read = |name: &str| {
                    let path = join(&[&this.model_dir, name]);
                    async move { read_file_to_string(&path).await }
                };
                let texts = rt::promise::all([read("tokenizer.json"), read("tokenizer_config.json")]).await?;
                let config = json::parse(&texts[1])?;
                let tokenizer = Tokenizer::new(&json::parse(&texts[0])?, &config)?;
                let frame = token_frame_of(&tokenizer, &config)?;
                let session = this.open_session().await?;
                Ok(Rc::new(Loaded { session, tokenizer, frame }))
            });
            *self.loading.borrow_mut() = Some(loading.clone());
            loading
        })
    }

    async fn embed_now(&self, texts: &[String], kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let loaded = self.load().await?;
        let prefix = match kind {
            KnowledgeEmbedKind::Query => &self.query_prefix,
            KnowledgeEmbedKind::Passage => &self.passage_prefix,
        };
        let mut truncated = 0;
        let mut encoded = Vec::with_capacity(texts.len());
        for (index, text) in texts.iter().enumerate() {
            let bare = loaded.tokenizer.encode_with(&format!("{prefix}{text}"), &BARE)?.ids;
            let (ids, cut) = frame_ids(&loaded.frame, &bare, self.max_tokens);
            truncated += usize::from(cut);
            encoded.push((ids, index));
        }
        if truncated > 0 {
            // A count only: the texts are entry bodies and never reach the log.
            self.logger.warn(&format!(
                "knowledge: {truncated} of {} {kind} text(s) exceeded {} tokens for {} and were truncated",
                texts.len(),
                self.max_tokens,
                self.model_id
            ));
        }
        // Batch similar lengths together so padding stays small.
        encoded.sort_by_key(|(ids, _)| ids.len());
        let mut out: Vec<Rc<[f32]>> = vec![Rc::default(); texts.len()];
        for batch in encoded.chunks(self.batch_size) {
            let ids: Vec<&[i64]> = batch.iter().map(|(ids, _)| ids.as_slice()).collect();
            let vectors = self.run_batch(&loaded, &ids).await?;
            for ((_, index), vector) in batch.iter().zip(vectors) {
                out[*index] = vector;
            }
        }
        Ok(out)
    }

    async fn run_batch(&self, loaded: &Loaded, batch: &[&[i64]]) -> Result<Vec<Rc<[f32]>>> {
        let rows = batch.len();
        let lengths: Vec<usize> = batch.iter().map(|ids| ids.len()).collect();
        let width = lengths.iter().copied().max().unwrap_or(0);
        let mut input_ids = vec![loaded.frame.pad; rows * width];
        let mut mask = vec![0_i64; rows * width];
        for (row, ids) in batch.iter().enumerate() {
            let start = row * width;
            input_ids[start..start + ids.len()].copy_from_slice(ids);
            mask[start..start + ids.len()].fill(1);
        }
        let (hidden, dims) = self.run(&loaded.session, input_ids, mask, rows, width).await?;
        let Some(hidden) = hidden.data.as_f32() else { return Err(Error::new("the model's output is not float32")) };
        mean_pool_normalized(hidden, &lengths, width, dims)
    }

    /// One forward pass of the model: ids and attention mask (rows × width) → its last hidden state (rows × width × dims).
    async fn run(&self, session: &InferenceSession, input_ids: Vec<i64>, mask: Vec<i64>, rows: usize, width: usize) -> Result<(Tensor, usize)> {
        let shape = [rows as i64, width as i64];
        let mut feeds = IndexMap::from([
            ("input_ids".to_owned(), Tensor::new("int64", input_ids, &shape)?),
            ("attention_mask".to_owned(), Tensor::new("int64", mask, &shape)?),
        ]);
        if session.input_names().iter().any(|name| name == "token_type_ids") {
            feeds.insert("token_type_ids".to_owned(), Tensor::new("int64", vec![0_i64; rows * width], &shape)?);
        }
        let mut result = session.run(feeds).await?;
        let output = match result.swap_remove("last_hidden_state") {
            Some(output) => Some(output),
            None => session.output_names().first().and_then(|name| result.swap_remove(name)),
        };
        let output = output.ok_or_else(|| Error::new("the model has no output"))?;
        let dims = output.dims.get(2).map_or(self.dimensions, |dims| *dims as usize);
        Ok((output, dims))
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
        let Some(this) = self.this.upgrade() else { return Ok(Vec::new()) };
        let texts = texts.to_vec();
        let before = self.queue.borrow().clone();
        let run = rt::spawn(async move {
            before.await;
            this.embed_now(&texts, kind).await
        });
        let settled = run.clone();
        *self.queue.borrow_mut() = rt::spawn(async move {
            let _ = settled.await;
        });
        run.await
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

/// What an embedder is made of: another one means another embedder.
#[derive(Clone, PartialEq)]
struct RuntimeEmbedderSpec {
    model_dir: String,
    model_id: String,
    dimensions: i64,
    max_tokens: Option<i64>,
    query_prefix: Option<String>,
    passage_prefix: Option<String>,
    thresholds: Option<KnowledgeVectorThresholds>,
}

/// What [`runtime_embedder_source`] answers.
pub struct RuntimeEmbedderSource {
    runtime: Rc<dyn KnowledgeRuntimePort>,
    options: RuntimeEmbedderOptions,
    /// The embedder of the runtime as last asked, and what it was made of.
    current: RefCell<Option<(RuntimeEmbedderSpec, Rc<OnnxSentenceEmbedder>)>>,
    listeners: Rc<Emitter<()>>,
    unsubscribe: Subscription,
}
#[async_trait(?Send)]
impl KnowledgeEmbedderSource for RuntimeEmbedderSource {
    /// Makes the embedder of the runtime as it is now, releasing the one before when it differs.
    fn current(&self) -> Option<Rc<dyn KnowledgeEmbedder>> {
        let spec = self.runtime.current().filter(|runtime| runtime.embedding_model_ready != Some(false)).map(|runtime| RuntimeEmbedderSpec {
            model_dir: runtime.embedding_model_dir,
            model_id: runtime.embedding_model_id,
            dimensions: runtime.embedding_dimensions,
            max_tokens: runtime.embedding_max_tokens,
            query_prefix: runtime.embedding_query_prefix,
            passage_prefix: runtime.embedding_passage_prefix,
            thresholds: runtime.embedding_thresholds,
        });
        let same = self.current.borrow().as_ref().map(|(of, _)| of) == spec.as_ref();
        if !same {
            let next = spec.map(|spec| {
                let embedder = OnnxSentenceEmbedder::new(OnnxEmbedderOptions {
                    model_dir: spec.model_dir.clone(),
                    model_id: spec.model_id.clone(),
                    dimensions: usize::try_from(spec.dimensions).unwrap_or(0),
                    max_tokens: spec.max_tokens.or(self.options.max_tokens),
                    query_prefix: spec.query_prefix.clone(),
                    passage_prefix: spec.passage_prefix.clone(),
                    thresholds: spec.thresholds,
                    threads: self.options.threads,
                    batch_size: self.options.batch_size,
                    logger: self.options.logger.clone(),
                });
                (spec, embedder)
            });
            let replaced = self.current.replace(next);
            if let Some((_, embedder)) = replaced {
                rt::spawn(async move { embedder.dispose().await }).detach();
            }
        }
        self.current.borrow().as_ref().map(|(_, embedder)| embedder.clone() as Rc<dyn KnowledgeEmbedder>)
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.listeners.on(move |()| listener())
    }
    async fn dispose(&self) {
        self.unsubscribe.off();
        self.listeners.remove_all();
        let embedder = self.current.borrow().as_ref().map(|(_, embedder)| embedder.clone());
        if let Some(embedder) = embedder {
            embedder.dispose().await;
        }
        drop(self.current.take());
    }
}

/// The embedder for the installed runtime (`KnowledgeRuntime::embedding_*`), made lazily and replaced (the old one released) when the
/// runtime changes. `None` while none is installed or while the runtime lacks its model's files (`embedding_model_ready: Some(false)`, an
/// install from before a model change): search then runs on BM25 and the graph alone.
pub fn runtime_embedder_source(runtime: Rc<dyn KnowledgeRuntimePort>, options: RuntimeEmbedderOptions) -> Rc<RuntimeEmbedderSource> {
    let listeners = Rc::new(Emitter::new());
    let told = listeners.clone();
    let unsubscribe = runtime.on_change(Rc::new(move |_| {
        told.emit(&());
    }));
    Rc::new(RuntimeEmbedderSource { runtime, options, current: RefCell::default(), listeners, unsubscribe })
}

#[cfg(test)]
#[path = "embedder_test.rs"]
mod embedder_test;
