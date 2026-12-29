//! Port of apps/daemon/src/devices/toolchain/lock.test.ts.
use super::*;
use rt::Error;
use rt::abort::AbortController;
use rt::testing::temp_dir;

async fn ran(path: &str) -> String {
    with_lock(path, &AbortSignal::never(), async || Ok("ran".to_owned())).await.unwrap()
}

/// lock: the owner pid is published while held and the lock is removed after the run
#[rt::test]
async fn the_owner_pid_is_published_while_held() {
    let dir = temp_dir("orq-lock-");
    let path = dir.join(".tool.lock");
    let held = with_lock(&path, &AbortSignal::never(), async || fs::read_file_to_string(&join(&[&path, "pid"])).await).await.unwrap();
    assert_eq!(held.trim(), rt::process::pid().to_string());
    assert!(fs::readdir(&dir).await.unwrap().is_empty());
}

/// lock: a young dir with no pid file is held (its owner is between mkdir and the rename); an old one is stale
#[rt::test]
async fn a_dir_without_a_pid_is_held_while_young() {
    let dir = temp_dir("orq-lock-");
    let path = dir.join(".tool.lock");
    fs::mkdir(&path, MkdirOptions::new()).await.unwrap();
    assert_eq!(inspect_lock(&path).await.unwrap(), LockOwner::Held);
    let abort = AbortController::new();
    let cancelled = Error::new("install cancelled");
    abort.abort_with(cancelled.clone());
    let refused = with_lock(&path, &abort.signal(), async || Ok(())).await;
    assert!(refused.unwrap_err().same(&cancelled));
    fs::write_file(&join(&[&path, "pid"]), "").await.unwrap();
    let old = (rt::time::now_ms() - 60_000) as f64 / 1000.0;
    fs::utimes(&path, old, old).await.unwrap();
    assert!(matches!(inspect_lock(&path).await.unwrap(), LockOwner::Stale { .. }));
    assert_eq!(ran(&path).await, "ran");
}

/// lock: one whose owner cannot be read is not taken over
#[rt::test]
async fn an_unreadable_owners_lock_is_not_taken_over() {
    let dir = temp_dir("orq-lock-");
    let path = dir.join(".tool.lock");
    // A directory stands in for a pid file whose read fails.
    fs::mkdir(&join(&[&path, "pid"]), MkdirOptions::RECURSIVE).await.unwrap();
    let old = (rt::time::now_ms() - 60_000) as f64 / 1000.0;
    fs::utimes(&path, old, old).await.unwrap();
    let refused = with_lock(&path, &AbortSignal::never(), async || Ok(())).await;
    assert_eq!(refused.unwrap_err().code(), Some("EISDIR"));
    assert_eq!(fs::readdir(&path).await.unwrap(), ["pid"]);
}

/// lock: a live owner holds it; a dead owner's lock is taken over
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_dead_owners_lock_is_taken_over() {
    let dir = temp_dir("orq-lock-");
    let path = dir.join(".tool.lock");
    fs::mkdir(&path, MkdirOptions::new()).await.unwrap();
    fs::write_file(&join(&[&path, "pid"]), rt::process::ppid().to_string()).await.unwrap();
    assert_eq!(inspect_lock(&path).await.unwrap(), LockOwner::Held);
    fs::write_file(&join(&[&path, "pid"]), "2147483646").await.unwrap();
    assert!(matches!(inspect_lock(&path).await.unwrap(), LockOwner::Stale { .. }));
    assert_eq!(ran(&path).await, "ran");
    assert!(fs::readdir(&dir).await.unwrap().is_empty(), "the stale dir is gone too");
}

/// Rust only: a taker whose future is dropped lets the next one in.
#[rt::test]
async fn a_dropped_taker_leaves_the_queue() {
    let dir = temp_dir("orq-lock-");
    let path = dir.join(".tool.lock");
    let signal = AbortSignal::never();
    let stuck = with_lock(&path, &signal, async || std::future::pending::<rt::Result<()>>().await);
    assert!(rt::time::timeout(50, stuck).await.is_none());
    assert_eq!(rt::time::timeout(5_000, ran(&path)).await.as_deref(), Some("ran"));
}
