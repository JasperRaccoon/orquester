//! Port of apps/daemon/src/providers/ttl-cache.ts
use indexmap::IndexMap;
use std::cell::RefCell;

struct Entry<T> {
    at: i64,
    value: T,
}

/// Minimal per-key TTL memoizer for provider listings. Bitbucket Cloud's REST budget has a ~1,000 req/h floor and the repo picker
/// re-lists workspaces + repos on every open: a short TTL absorbs that without ever serving stale data for long. Failed fetches
/// are not cached. Kept by a module, it lives in a `thread_local!` as an `Rc<TtlCache<T>>`, cloned out before the await.
pub struct TtlCache<T> {
    ttl_ms: i64,
    entries: RefCell<IndexMap<String, Entry<T>>>,
}
impl<T: Clone> TtlCache<T> {
    pub fn new(ttl_ms: i64) -> Self {
        Self { ttl_ms, entries: RefCell::default() }
    }
    /// The value cached under `key`, or `fetcher`'s, cached from when it settles.
    pub async fn get<F: Future<Output = rt::Result<T>>>(&self, key: &str, fetcher: impl FnOnce() -> F) -> rt::Result<T> {
        let hit = self.entries.borrow().get(key).filter(|hit| rt::time::now_ms() - hit.at <= self.ttl_ms).map(|hit| hit.value.clone());
        if let Some(value) = hit {
            return Ok(value);
        }
        let value = fetcher().await?;
        let entry = Entry { at: rt::time::now_ms(), value: value.clone() };
        self.entries.borrow_mut().insert(key.to_owned(), entry);
        Ok(value)
    }
    /// Forget `key`.
    pub fn invalidate(&self, key: &str) {
        self.entries.borrow_mut().shift_remove(key);
    }
}

#[cfg(test)]
#[path = "ttl_cache_test.rs"]
mod ttl_cache_test;
