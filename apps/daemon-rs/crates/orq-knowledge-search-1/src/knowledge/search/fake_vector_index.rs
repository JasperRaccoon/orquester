//! Port of apps/daemon/src/knowledge/search/fake-vector-index.ts
//!
//! An in-memory [`KnowledgeVectorIndex`] for tests: chunk vectors set by hand, the port's semantics (accept before score, L2-normalized entry
//! means, a generation bumped on every change), with generation changes matching the production port.
use super::concept_vectors::dot;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeChunkScore, KnowledgeVectorHit, KnowledgeVectorIndex, KnowledgeVectorSpan, KnowledgeVectorThresholds};
use orq_knowledge_transfer_1::knowledge::search::embedder::{OnnxEmbedderOptions, OnnxSentenceEmbedder};
use rt::{Result, sort, str16};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

pub const FAKE_THRESHOLDS: KnowledgeVectorThresholds = KnowledgeVectorThresholds { minimum: 0.3, good: 0.5, strong: 0.7, duplicate: 0.9 };

fn normalize(vector: &[f32]) -> Rc<[f32]> {
    let norm = vector.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt();
    let norm = if norm == 0.0 { 1.0 } else { norm };
    vector.iter().map(|x| (f64::from(*x) / norm) as f32).collect()
}

/// Where the fake says chunk `i` is in the body.
fn span_of(i: usize) -> KnowledgeVectorSpan {
    KnowledgeVectorSpan { start: i * 100, end: i * 100 + 100 }
}

/// The unit vector along the axis `at` in `dims` dimensions.
pub fn axis(dims: usize, at: usize) -> Vec<f32> {
    let mut v = vec![0.0; dims];
    v[at] = 1.0;
    v
}

/// A unit vector with cosine `cos` to the base axis, leaning toward `side` (another axis). Two vectors around the same base with different sides
/// have cosine `cos_a * cos_b`.
pub fn around(dims: usize, base: usize, side: usize, cos: f64) -> Vec<f32> {
    let mut v = vec![0.0; dims];
    v[base] = cos as f32;
    v[side] = (1.0 - cos * cos).max(0.0).sqrt() as f32;
    v
}

/// The directory of the pinned model's files (ORQUESTER_KG_MODEL_DIR, a transformers.js `localModelPath`), which the ignored real-model tests need.
pub fn model_dir() -> String {
    std::env::var("ORQUESTER_KG_MODEL_DIR").expect("ORQUESTER_KG_MODEL_DIR is set")
}

/// The pinned model over the files in `model_dir`.
pub fn pinned(model_dir: String) -> Rc<OnnxSentenceEmbedder> {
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

pub struct FakeVectorIndex {
    /// "fake/model" at first; `None`: no embedder.
    pub model: RefCell<Option<String>>,
    /// [`FAKE_THRESHOLDS`] at first.
    pub limits: Cell<Option<KnowledgeVectorThresholds>>,
    /// What `embed_query` answers (`None`, as at first: embeddings unavailable).
    pub query_vector: RefCell<Option<Rc<dyn Fn(&str) -> Option<Rc<[f32]>>>>>,
    chunks: RefCell<IndexMap<String, Vec<Rc<[f32]>>>>,
    means: RefCell<IndexMap<String, Rc<[f32]>>>,
    changes: Cell<i64>,
}
impl Default for FakeVectorIndex {
    fn default() -> Self {
        Self::new()
    }
}
impl FakeVectorIndex {
    pub fn new() -> Self {
        Self {
            model: RefCell::new(Some("fake/model".to_owned())),
            limits: Cell::new(Some(FAKE_THRESHOLDS)),
            query_vector: RefCell::default(),
            chunks: RefCell::default(),
            means: RefCell::default(),
            changes: Cell::new(0),
        }
    }
    /// Set an entry's chunk vectors (each normalized); bumps the generation.
    pub fn set(&self, entry_id: &str, chunk_vectors: impl IntoIterator<Item = Vec<f32>>) -> &Self {
        let vectors = chunk_vectors.into_iter().map(|vector| normalize(&vector)).collect();
        self.chunks.borrow_mut().insert(entry_id.to_owned(), vectors);
        self.means.borrow_mut().swap_remove(entry_id);
        self.changes.set(self.changes.get() + 1);
        self
    }
}
#[async_trait(?Send)]
impl KnowledgeVectorIndex for FakeVectorIndex {
    fn model_id(&self) -> Option<String> {
        self.model.borrow().clone()
    }
    fn thresholds(&self) -> Option<KnowledgeVectorThresholds> {
        self.model.borrow().as_ref().and(self.limits.get())
    }
    async fn embed_query(&self, text: &str) -> Result<Option<Rc<[f32]>>> {
        let query_vector = self.model.borrow().as_ref().and(self.query_vector.borrow().clone());
        Ok(query_vector.and_then(|query_vector| query_vector(text)))
    }
    fn search(&self, query: &[f32], accept: &dyn Fn(&str) -> bool, limit: usize, minimum: Option<f64>) -> Vec<KnowledgeVectorHit> {
        let floor = minimum.or(self.limits.get().map(|limits| limits.minimum)).unwrap_or(0.0);
        let chunks = self.chunks.borrow().clone();
        let mut hits: Vec<KnowledgeVectorHit> = Vec::new();
        for (entry_id, vectors) in &chunks {
            if !accept(entry_id) {
                continue;
            }
            let scores: Vec<f64> = vectors.iter().map(|vector| dot(query, vector)).collect();
            let mut best = f64::NEG_INFINITY;
            let mut chunk = 0;
            for (i, score) in scores.iter().enumerate() {
                if *score > best {
                    best = *score;
                    chunk = i;
                }
            }
            if best < floor {
                continue;
            }
            hits.push(KnowledgeVectorHit {
                entry_id: entry_id.clone(),
                score: best,
                chunk,
                chunks: vectors.len(),
                span: span_of(chunk),
                chunk_scores: (vectors.len() > 1)
                    .then(|| scores.iter().enumerate().map(|(i, score)| KnowledgeChunkScore { score: *score, span: span_of(i) }).collect()),
            });
        }
        sort::sort_by(&mut hits, |a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal).then_with(|| str16::compare(&a.entry_id, &b.entry_id)));
        hits.truncate(limit);
        hits
    }
    fn entry_vector(&self, entry_id: &str) -> Option<Rc<[f32]>> {
        self.model.borrow().as_ref()?;
        if let Some(cached) = self.means.borrow().get(entry_id) {
            return Some(cached.clone());
        }
        let chunks = self.chunks.borrow();
        let vectors = chunks.get(entry_id)?;
        let mut sum = vec![0.0f32; vectors.first()?.len()];
        for vector in vectors {
            for (total, x) in sum.iter_mut().zip(vector.iter()) {
                *total += x;
            }
        }
        let mean = normalize(&sum);
        self.means.borrow_mut().insert(entry_id.to_owned(), mean.clone());
        Some(mean)
    }
    fn embedded_ids(&self) -> Rc<[String]> {
        if self.model.borrow().is_some() { self.chunks.borrow().keys().cloned().collect() } else { Rc::default() }
    }
    fn generation(&self) -> i64 {
        self.changes.get()
    }
}

#[cfg(test)]
#[path = "fake_vector_index_test.rs"]
mod fake_vector_index_test;
