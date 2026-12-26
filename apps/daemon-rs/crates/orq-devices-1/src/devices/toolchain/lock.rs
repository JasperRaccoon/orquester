//! Port of apps/daemon/src/devices/toolchain/lock.ts: one install at a time per key, an in-process queue plus a lock directory
//! (`<path>` holding the owner's pid) so a second daemon on the same appdir waits too.
//!
//! The pid file is written atomically inside the dir (temp file + rename), so a reader never sees half of it. A lock whose owner
//! pid is gone is stale and taken over; a dir with no readable pid is held while it is young (its owner may be between `mkdir`
//! and the rename) and stale only after [`EMPTY_LOCK_STALE_MS`]. A takeover renames the stale dir aside and removes it only if it
//! is still the same dir it judged (same inode), so it never removes a lock another daemon just took.
use rt::abort::AbortSignal;
use std::future::Future;

/// A lock dir without a readable pid file is taken over only once it is this old.
pub const EMPTY_LOCK_STALE_MS: i64 = 30_000;
const POLL_MS: i64 = 500;

/// What a lock dir is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockOwner {
    Free,
    Held,
    Stale { ino: i64 },
}

/// What the lock dir at `path` is now: free, held by a live owner (or too young to judge), or stale.
pub async fn inspect_lock(path: &str) -> LockOwner {
    todo!()
}

/// Run `f` holding the lock `path` (a directory). `f` is called once the lock is held. Dropping the future drops `f`'s: a caller
/// that does not await it spawns it.
pub async fn with_lock<T, F, Fut>(path: &str, signal: &AbortSignal, f: F) -> rt::Result<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = rt::Result<T>>,
{
    todo!()
}
