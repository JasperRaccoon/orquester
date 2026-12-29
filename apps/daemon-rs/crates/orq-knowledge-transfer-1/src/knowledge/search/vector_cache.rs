//! Port of apps/daemon/src/knowledge/search/vector-cache.ts
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_linking_1::knowledge::store::fs::write_file_atomic;
use indexmap::IndexMap;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::join;
use rt::{Error, Promise, Regex, Result, json, re};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;
use zod::z;

const MANIFEST: &str = "vectors.json";
static FILE: LazyLock<Regex> = LazyLock::new(|| re!(r"^vectors-\d+\.bin$").clone());

zod::schema! {
    static MANIFEST_SCHEMA = z::object([
        ("version", z::literal(1)),
        ("modelId", z::string()),
        ("dimensions", z::number().int().positive()),
        ("chunker", z::string()),
        ("input", z::string().optional()),
        ("file", z::string().regex(&FILE)),
        ("vectors", z::number().int().nonnegative()),
        ("entries", z::record_of(z::tuple([z::number().int().nonnegative(), z::number().int().positive()]))),
    ]);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: i64,
    model_id: String,
    dimensions: usize,
    chunker: String,
    /// `EMBEDDING_INPUT_VERSION` of the text the rows were embedded from (absent in a cache written before it existed).
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<String>,
    file: String,
    /// Vectors in `file` that the manifest accounts for (later bytes are an interrupted append).
    vectors: usize,
    /// Cache key → [first vector, vector count].
    entries: IndexMap<String, (usize, usize)>,
}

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

/// Chunk vectors per cache key (a sha256 hex: `vector_cache_key` in `vector_index.rs`) under `knowledge_index_dir` ("a disposable
/// cache"): one append-only `vectors-<generation>.bin` of little-endian float32 rows and a `vectors.json` manifest written atomically after
/// appends. Anything unexpected (an unreadable manifest, another model, dimensions, chunker or embedding input version, a row past the end
/// of the file) discards the cache, which is then rebuilt from the entries. Compaction writes a new generation and drops the old file.
///
/// A directory that cannot be written costs the persistence only: the rows stay readable in memory.
///
/// Writes run one after another, and finish even when the caller drops the future once it was polled.
pub struct VectorCache {
    dir: String,
    model_id: String,
    dimensions: usize,
    logger: Rc<dyn KnowledgeLogger>,
    manifest: RefCell<Manifest>,
    rows: RefCell<IndexMap<String, Rc<[f32]>>>,
    dirty: Cell<bool>,
    /// Whether `file` is known to end at the manifest's last row (a failed append may leave bytes past it).
    aligned: Cell<bool>,
    /// A write failed since the last one that worked: the next failures are not logged again.
    failing: Cell<bool>,
    /// Settled once every write asked for so far is done.
    chain: RefCell<Promise<()>>,
    this: Weak<Self>,
}
impl VectorCache {
    /// Reads the cache in `dir`, or starts an empty one there; never fails for the disk.
    pub async fn open(options: VectorCacheOptions) -> Rc<VectorCache> {
        let logger = options.logger.clone().unwrap_or_else(rt::console::console);
        let (manifest, rows) = match read_cache(&options).await {
            Ok((manifest, rows)) => (Some(manifest), rows),
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    logger.warn(&format!("knowledge: rebuilding the embedding cache ({})", error.message()));
                }
                (None, IndexMap::new())
            }
        };
        let found = manifest.is_some();
        let manifest = manifest.unwrap_or_else(|| Manifest {
            version: 1,
            model_id: options.model_id.clone(),
            dimensions: options.dimensions,
            chunker: options.chunker,
            input: Some(options.input),
            file: format!("vectors-{}.bin", rt::time::now_ms()),
            vectors: 0,
            entries: IndexMap::new(),
        });
        let cache = Rc::new_cyclic(|this| VectorCache {
            dir: options.dir,
            model_id: options.model_id,
            dimensions: options.dimensions,
            logger,
            manifest: RefCell::new(manifest),
            rows: RefCell::new(rows),
            dirty: Cell::new(!found),
            aligned: Cell::new(false),
            failing: Cell::new(false),
            chain: RefCell::new(Promise::resolved(())),
            this: this.clone(),
        });
        cache.remove_stray_files().await;
        let _ = cache.flush().await;
        cache
    }
    pub fn model_id(&self) -> &str {
        &self.model_id
    }
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }
    /// The key's chunk vectors, row after row (`count * dimensions` floats).
    pub fn get(&self, key: &str) -> Option<Rc<[f32]>> {
        self.rows.borrow().get(key).cloned()
    }
    /// Appends the rows now; the manifest lands on the next [`Self::flush`]. Rows that cannot be written are kept in memory only.
    pub async fn put(&self, key: &str, vectors: Rc<[f32]>) -> Result<()> {
        let key = key.to_owned();
        self.serialize(|cache| async move {
            let dims = cache.dimensions;
            if vectors.is_empty() || !vectors.len().is_multiple_of(dims) {
                return Err(Error::new("vector rows do not match the dimensions"));
            }
            if cache.rows.borrow().contains_key(&key) {
                return Ok(());
            }
            cache.rows.borrow_mut().insert(key.clone(), vectors.clone());
            if let Err(error) = cache.append(&vectors).await {
                cache.write_failed(&error);
                return Ok(());
            }
            let count = vectors.len() / dims;
            {
                let mut manifest = cache.manifest.borrow_mut();
                let first = manifest.vectors;
                manifest.entries.insert(key, (first, count));
                manifest.vectors += count;
            }
            cache.dirty.set(true);
            Ok(())
        })
        .await
    }

    /// Writes the rows right after the manifest's last one.
    async fn append(&self, rows: &[f32]) -> Result<()> {
        let path = join(&[&self.dir, &self.manifest.borrow().file]);
        if !self.aligned.get() {
            fs::mkdir(&self.dir, MkdirOptions::RECURSIVE).await?;
            let end = self.manifest.borrow().vectors * self.dimensions * 4;
            match fs::truncate(&path, end as i64).await {
                Err(error) if error.code() != Some("ENOENT") => return Err(error),
                _ => {}
            }
        }
        self.aligned.set(false);
        fs::append_file(&path, to_bytes(rows)).await?;
        self.aligned.set(true);
        self.failing.set(false);
        Ok(())
    }

    /// Writes the manifest when rows were appended since.
    pub async fn flush(&self) -> Result<()> {
        self.serialize(|cache| async move { if cache.dirty.get() { cache.write_manifest().await } else { Ok(()) } }).await
    }
    /// Forget every hash not in `live`; compact when the dead rows outnumber the live ones.
    pub async fn retain(&self, live: HashSet<String>) -> Result<()> {
        self.serialize(|cache| async move {
            let before = cache.rows.borrow().len();
            cache.rows.borrow_mut().retain(|hash, _| live.contains(hash));
            let removed = cache.rows.borrow().len() != before;
            let live_rows = cache.rows.borrow().values().map(|rows| rows.len() / cache.dimensions).sum::<usize>();
            let dead = cache.manifest.borrow().vectors as i64 - live_rows as i64;
            if dead > live_rows.max(256) as i64 {
                return cache.compact().await;
            }
            if removed {
                {
                    let rows = cache.rows.borrow();
                    cache.manifest.borrow_mut().entries.retain(|hash, _| rows.contains_key(hash));
                }
                cache.write_manifest().await?;
            }
            Ok(())
        })
        .await
    }

    async fn compact(&self) -> Result<()> {
        let dims = self.dimensions;
        let previous = self.manifest.borrow().file.clone();
        let generation = re!(r"^vectors-(\d+)\.bin$").exec(&previous).map_or(0.0, |found| rt::num::number(found.str(1)));
        let file = format!("vectors-{}.bin", rt::num::to_string((rt::time::now_ms() as f64).max(generation + 1.0)));
        let mut data = Vec::new();
        let mut entries = IndexMap::new();
        let mut offset = 0;
        for (hash, rows) in self.rows.borrow().iter() {
            data.extend_from_slice(&to_bytes(rows));
            entries.insert(hash.clone(), (offset / dims, rows.len() / dims));
            offset += rows.len();
        }
        fs::write_file(&join(&[&self.dir, &file]), data).await?;
        {
            let mut manifest = self.manifest.borrow_mut();
            manifest.file = file.clone();
            manifest.vectors = offset / dims;
            manifest.entries = entries;
        }
        self.write_manifest().await?;
        if previous != file {
            fs::rm(&join(&[&self.dir, &previous]), RmOptions::FORCE).await?;
        }
        Ok(())
    }

    async fn write_manifest(&self) -> Result<()> {
        let text = json::stringify(&*self.manifest.borrow());
        write_file_atomic(&join(&[&self.dir, MANIFEST]), text).await?;
        self.dirty.set(false);
        self.failing.set(false);
        Ok(())
    }

    async fn remove_stray_files(&self) {
        let current = self.manifest.borrow().file.clone();
        for name in fs::readdir(&self.dir).await.unwrap_or_default() {
            if FILE.test(&name) && name != current {
                let _ = fs::rm(&join(&[&self.dir, &name]), RmOptions::FORCE).await;
            }
        }
    }

    fn write_failed(&self, error: &Error) {
        if !self.failing.replace(true) {
            self.logger.warn(&format!("knowledge: embedding cache write failed ({})", error.message()));
        }
    }

    /// Runs `task` once every write before it is done, and logs its failure. It runs to its end even when the caller stops waiting.
    fn serialize<F: Future<Output = Result<()>> + 'static>(&self, task: impl FnOnce(Rc<Self>) -> F + 'static) -> Promise<Result<()>> {
        let Some(this) = self.this.upgrade() else { return Promise::resolved(Ok(())) };
        let before = self.chain.borrow().clone();
        let run = rt::spawn(async move {
            before.await;
            let done = task(this.clone()).await;
            if let Err(error) = &done {
                this.write_failed(error);
            }
            done
        });
        let settled = run.clone();
        *self.chain.borrow_mut() = rt::spawn(async move { let _ = settled.await; });
        run
    }
}

/// Little-endian float32s.
fn to_bytes(rows: &[f32]) -> Vec<u8> {
    rows.iter().flat_map(|value| value.to_le_bytes()).collect()
}

/// The cache on disk and its rows by key; an error for anything unexpected.
async fn read_cache(options: &VectorCacheOptions) -> Result<(Manifest, IndexMap<String, Rc<[f32]>>)> {
    let text = fs::read_file_to_string(&join(&[&options.dir, MANIFEST])).await?;
    let manifest: Manifest = json::from_value(MANIFEST_SCHEMA.parse(&json::parse(&text)?)?)?;
    if manifest.model_id != options.model_id || manifest.dimensions != options.dimensions {
        return Err(Error::new("made by another model"));
    }
    if manifest.chunker != options.chunker || manifest.input.as_deref() != Some(&options.input) {
        return Err(Error::new("made from other chunks or embedding input"));
    }
    let path = join(&[&options.dir, &manifest.file]);
    let bytes = fs::read_file(&path).await?;
    let row = manifest.dimensions.saturating_mul(4);
    let need = manifest.vectors.saturating_mul(row);
    if bytes.len() < need {
        return Err(Error::new("the vector file is shorter than its manifest"));
    }
    if bytes.len() > need {
        fs::truncate(&path, need as i64).await?;
    }
    let mut rows = IndexMap::with_capacity(manifest.entries.len());
    for (hash, &(first, count)) in &manifest.entries {
        let end = first.saturating_add(count);
        if !re!(r"^[0-9a-f]{64}$").test(hash) || end > manifest.vectors {
            return Err(Error::new("a row is outside the vector file"));
        }
        let floats = bytes[first * row..end * row].chunks_exact(4).map(|unit| f32::from_le_bytes([unit[0], unit[1], unit[2], unit[3]]));
        rows.insert(hash.clone(), floats.collect());
    }
    Ok((manifest, rows))
}
