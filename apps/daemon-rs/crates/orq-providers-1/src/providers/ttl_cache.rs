//! Port of apps/daemon/src/providers/ttl-cache.ts
use indexmap::IndexMap;
use std::cell::{Cell, RefCell};

struct Entry<T> {
    at: i64,
    value: T,
}

/// Minimal per-key TTL memoizer for provider listings. Bitbucket Cloud's REST budget has a ~1,000 req/h floor and the repo picker
/// re-lists workspaces + repos on every open: a short TTL absorbs that without ever serving stale data for long. Failed fetches
/// are not cached, nor one an `invalidate` overtook. Kept by a module, it lives in a `thread_local!` as an `Rc<TtlCache<T>>`, cloned out before the await.
pub struct TtlCache<T> {
    ttl_ms: i64,
    entries: RefCell<IndexMap<String, Entry<T>>>,
    /// Counts every key's: a fetch in flight under another key only loses its caching.
    invalidations: Cell<u64>,
}
impl<T: Clone> TtlCache<T> {
    pub fn new(ttl_ms: i64) -> Self {
        Self { ttl_ms, entries: RefCell::default(), invalidations: Cell::new(0) }
    }
    /// The value cached under `key`, or `fetcher`'s, cached from when it settles.
    pub async fn get<F: Future<Output = rt::Result<T>>>(&self, key: &str, fetcher: impl FnOnce() -> F) -> rt::Result<T> {
        let hit = self.entries.borrow().get(key).filter(|hit| rt::time::now_ms() - hit.at <= self.ttl_ms).map(|hit| hit.value.clone());
        if let Some(value) = hit {
            return Ok(value);
        }
        let before = self.invalidations.get();
        let value = fetcher().await?;
        if self.invalidations.get() == before {
            let entry = Entry { at: rt::time::now_ms(), value: value.clone() };
            self.entries.borrow_mut().insert(key.to_owned(), entry);
        }
        Ok(value)
    }
    /// Forget `key`, also what a fetch in flight is about to answer.
    pub fn invalidate(&self, key: &str) {
        self.invalidations.set(self.invalidations.get() + 1);
        self.entries.borrow_mut().shift_remove(key);
    }
}

#[cfg(test)]
#[path = "ttl_cache_test.rs"]
mod ttl_cache_test;
