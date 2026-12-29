//! Port of apps/daemon/src/providers/ttl-cache.test.ts
use super::TtlCache;
use std::cell::Cell;

/// returns the cached value within the TTL and refetches after it expires
#[rt::test(paused)]
async fn cached_within_the_ttl_refetched_after() {
    rt::time::mock_now(0);
    let fetches = Cell::new(0);
    let cache = TtlCache::new(1000);
    let fetcher = || async {
        fetches.set(fetches.get() + 1);
        Ok(format!("v{}", fetches.get()))
    };
    assert_eq!(cache.get("k", fetcher).await.unwrap(), "v1");
    rt::time::advance(999).await;
    assert_eq!(cache.get("k", fetcher).await.unwrap(), "v1"); // still fresh
    rt::time::advance(2).await;
    assert_eq!(cache.get("k", fetcher).await.unwrap(), "v2"); // expired → refetched
    assert_eq!(fetches.get(), 2);
}

/// keys are independent and invalidate() drops a single key
#[rt::test]
async fn keys_are_independent() {
    let cache = TtlCache::new(60_000);
    assert_eq!(cache.get("a", || async { Ok(1) }).await.unwrap(), 1);
    assert_eq!(cache.get("b", || async { Ok(2) }).await.unwrap(), 2);
    cache.invalidate("a");
    assert_eq!(cache.get("a", || async { Ok(3) }).await.unwrap(), 3); // a refetched
    assert_eq!(cache.get("b", || async { Ok(4) }).await.unwrap(), 2); // b still cached
}

/// a failed fetch is not cached
#[rt::test]
async fn a_failed_fetch_is_not_cached() {
    let cache = TtlCache::new(60_000);
    assert!(cache.get("k", || async { Err(rt::Error::new("boom")) }).await.is_err());
    assert_eq!(cache.get("k", || async { Ok("ok") }).await.unwrap(), "ok");
}

/// a fetch that invalidate() overtook is answered but not cached
#[rt::test]
async fn an_overtaken_fetch_is_not_cached() {
    let cache = TtlCache::new(60_000);
    let overtaken = cache.get("k", || async {
        cache.invalidate("k");
        Ok("old")
    });
    assert_eq!(overtaken.await.unwrap(), "old");
    assert_eq!(cache.get("k", || async { Ok("new") }).await.unwrap(), "new");
}
