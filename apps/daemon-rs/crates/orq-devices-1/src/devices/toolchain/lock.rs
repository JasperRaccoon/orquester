//! Port of apps/daemon/src/devices/toolchain/lock.ts: one install at a time per key, an in-process queue plus a lock directory
//! (`<path>` holding the owner's pid) so a second daemon on the same appdir waits too.
//!
//! The pid file is written atomically inside the dir (temp file + rename), so a reader never sees half of it. A lock whose owner
//! pid is gone is stale and taken over; a dir with no pid is held while it is young (its owner may be between `mkdir`
//! and the rename) and stale only after [`EMPTY_LOCK_STALE_MS`]. A takeover renames the stale dir aside and removes it only if it
//! is still the same dir it judged (same inode), so it never removes a lock another daemon just took.
use crate::devices::android::procs::{delay, is_process_alive};
use rt::abort::AbortSignal;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::join;
use rt::{Deferred, Promise, num, str16};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;

thread_local!(static QUEUES: RefCell<HashMap<String, Promise<()>>> = RefCell::default());

/// A lock dir without a pid is taken over only once it is this old.
pub const EMPTY_LOCK_STALE_MS: i64 = 30_000;
const POLL_MS: i64 = 500;

/// What a lock dir is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockOwner {
    Free,
    Held,
    Stale { ino: i64 },
}

/// What the lock dir at `path` is now: free, held by a live owner (or too young to judge), or stale. Fails when its owner cannot
/// be read.
pub async fn inspect_lock(path: &str) -> rt::Result<LockOwner> {
    let Ok(info) = fs::stat(path).await else { return Ok(LockOwner::Free) };
    let owner = match fs::read_file_to_string(&join(&[path, "pid"])).await {
        Err(error) if error.code() == Some("ENOENT") => String::new(),
        read => read?,
    };
    let owner = num::number(str16::trim(&owner));
    if num::is_integer(owner) && owner > 0.0 {
        let owner = owner as i64;
        // Our own pid: a crashed earlier run of this pid (this process queues its own takers first).
        let held = owner != rt::process::pid() && is_process_alive(owner, None).await?;
        return Ok(if held { LockOwner::Held } else { LockOwner::Stale { ino: info.ino } });
    }
    Ok(if rt::time::now_ms() as f64 - info.mtime_ms() > EMPTY_LOCK_STALE_MS as f64 { LockOwner::Stale { ino: info.ino } } else { LockOwner::Held })
}

/// Move a stale lock aside and remove it, unless it is no longer the dir that was judged.
async fn take_over(path: &str, ino: i64) -> rt::Result<()> {
    let aside = format!("{path}.stale-{}", &rt::crypto::random_uuid()[..8]);
    if fs::rename(path, &aside).await.is_err() {
        return Ok(()); // gone already, or someone else moved it
    }
    if fs::stat(&aside).await.is_ok_and(|moved| moved.ino != ino) {
        // Another daemon took the lock in between: put its dir back.
        let _ = fs::rename(&aside, path).await;
        return Ok(());
    }
    fs::rm(&aside, RmOptions::RECURSIVE_FORCE).await
}

async fn acquire_dir(path: &str, signal: &AbortSignal) -> rt::Result<()> {
    loop {
        signal.throw_if_aborted()?;
        let taken = async {
            fs::mkdir(path, MkdirOptions::new()).await?;
            let temporary = join(&[path, &format!(".pid-{}", &rt::crypto::random_uuid()[..8])]);
            fs::write_file(&temporary, rt::process::pid().to_string()).await?;
            fs::rename(&temporary, &join(&[path, "pid"])).await
        }
        .await;
        match taken {
            Ok(()) => return Ok(()),
            Err(error) if error.code() != Some("EEXIST") => return Err(error),
            Err(_) => {}
        }
        match inspect_lock(path).await? {
            LockOwner::Stale { ino } => take_over(path, ino).await?,
            LockOwner::Free => {}
            LockOwner::Held => delay(POLL_MS, Some(signal)).await?,
        }
    }
}

/// This taker's place in the path's queue: leaving it lets the next one in, even when the taker's future is dropped.
struct Turn<'a> {
    path: &'a str,
    mine: Deferred<()>,
    chained: Promise<()>,
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.mine.resolve(());
        QUEUES.with_borrow_mut(|queues| {
            if queues.get(self.path).is_some_and(|last| last.ptr_eq(&self.chained)) {
                queues.remove(self.path);
            }
        });
    }
}

/// Run `f` holding the lock `path` (a directory). `f` is called once the lock is held. Dropping the future drops `f`'s: a caller
/// that does not await it spawns it.
pub async fn with_lock<T, F, Fut>(path: &str, signal: &AbortSignal, f: F) -> rt::Result<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = rt::Result<T>>,
{
    let previous = QUEUES.with_borrow(|queues| queues.get(path).cloned()).unwrap_or_else(|| Promise::resolved(()));
    let mine = Deferred::new();
    let chained = rt::spawn({
        let (previous, mine) = (previous.clone(), mine.promise());
        async move {
            previous.await;
            mine.await;
        }
    });
    QUEUES.with_borrow_mut(|queues| queues.insert(path.to_owned(), chained.clone()));
    let _turn = Turn { path, mine, chained };
    previous.await;
    acquire_dir(path, signal).await?;
    let result = f().await;
    fs::rm(path, RmOptions::RECURSIVE_FORCE).await?;
    result
}

#[cfg(test)]
#[path = "lock_test.rs"]
mod lock_test;
