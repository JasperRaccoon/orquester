//! Port of apps/daemon/src/knowledge/search/vector-cache.ts
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::Result;
use std::collections::HashSet;
use std::rc::{Rc, Weak};

/// Options of [`VectorCache::open`].
#[derive(Clone, Default)]
pub struct VectorCacheOptions {
    pub dir: String,
    pub model_id: String,
    pub dimensions: usize,
    /// `CHUNKER_VERSION`.
    pub chunker: String,
    /// `EMBEDDING_INPUT_VERSION`.
    pub input: String,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// Chunk vectors per cache key (a sha256 hex: `vector_cache_key` in `vector_index.rs`) under `knowledge_index_dir` (spec: "a disposable
/// cache"): one append-only `vectors-<generation>.bin` of little-endian float32 rows and a `vectors.json` manifest written atomically after
/// appends. Anything unexpected (an unreadable manifest, another model, dimensions, chunker or embedding input version, a row past the end
/// of the file) discards the cache, which is then rebuilt from the entries. Compaction writes a new generation and drops the old file.
///
/// Writes run one after another, and finish even when the caller drops the future once it was polled.
pub struct VectorCache {
    dir: String,
    model_id: String,
    dimensions: usize,
    logger: Rc<dyn KnowledgeLogger>,
    this: Weak<Self>,
}
impl VectorCache {
    /// Reads the cache in `dir`, or starts an empty one there.
    pub async fn open(options: VectorCacheOptions) -> Result<Rc<VectorCache>> {
        todo!()
    }
    pub fn model_id(&self) -> &str {
        &self.model_id
    }
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }
    /// The key's chunk vectors, row after row (`count * dimensions` floats).
    pub fn get(&self, key: &str) -> Option<Rc<[f32]>> {
        todo!()
    }
    /// Appends the rows now; the manifest lands on the next [`Self::flush`].
    pub async fn put(&self, key: &str, vectors: Rc<[f32]>) -> Result<()> {
        todo!()
    }
    /// Writes the manifest when rows were appended since.
    pub async fn flush(&self) -> Result<()> {
        todo!()
    }
    /// Forget every hash not in `live`; compact when the dead rows outnumber the live ones.
    pub async fn retain(&self, live: HashSet<String>) -> Result<()> {
        todo!()
    }
}
