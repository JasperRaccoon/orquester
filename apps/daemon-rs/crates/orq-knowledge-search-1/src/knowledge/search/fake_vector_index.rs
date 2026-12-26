//! Port of apps/daemon/src/knowledge/search/fake-vector-index.ts
//!
//! An in-memory [`KnowledgeVectorIndex`] for tests: chunk vectors set by hand, the port's semantics (accept before score, L2-normalized entry
//! means, a generation bumped on every change), with generation changes matching the production port.
use async_trait::async_trait;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeVectorHit, KnowledgeVectorIndex, KnowledgeVectorThresholds};
use rt::Result;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub const FAKE_THRESHOLDS: KnowledgeVectorThresholds = KnowledgeVectorThresholds { minimum: 0.3, good: 0.5, strong: 0.7, duplicate: 0.9 };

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

pub struct FakeVectorIndex {
    /// "fake/model" at first; `None`: no embedder.
    pub model: RefCell<Option<String>>,
    /// [`FAKE_THRESHOLDS`] at first.
    pub limits: Cell<Option<KnowledgeVectorThresholds>>,
    /// What `embed_query` answers (`None`, as at first: embeddings unavailable).
    pub query_vector: RefCell<Option<Rc<dyn Fn(&str) -> Option<Rc<[f32]>>>>>,
}
impl Default for FakeVectorIndex {
    fn default() -> Self {
        Self::new()
    }
}
impl FakeVectorIndex {
    pub fn new() -> Self {
        todo!()
    }
    /// Set an entry's chunk vectors (each normalized); bumps the generation.
    pub fn set(&self, entry_id: &str, chunk_vectors: impl IntoIterator<Item = Vec<f32>>) -> &Self {
        todo!()
    }
    pub fn remove(&self, entry_id: &str) {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeVectorIndex for FakeVectorIndex {
    fn model_id(&self) -> Option<String> {
        self.model.borrow().clone()
    }
    fn thresholds(&self) -> Option<KnowledgeVectorThresholds> {
        todo!()
    }
    async fn embed_query(&self, text: &str) -> Result<Option<Rc<[f32]>>> {
        todo!()
    }
    fn search(&self, query: &[f32], accept: &dyn Fn(&str) -> bool, limit: usize, minimum: Option<f64>) -> Vec<KnowledgeVectorHit> {
        todo!()
    }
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
