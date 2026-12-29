//! For ported tests: the fixtures of `apps/daemon`, read where they are, and temporary directories.
use crate::fs::{MkdirOptions, RmOptions, sync};
use crate::{os, path};
use rt_core::{Error, LocalBoxFuture, Result};
use rt_js::json::{self, Value};
use std::cell::RefCell;
use std::ops::Deref;
use std::os::fd::RawFd;
use std::rc::Rc;

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../..");

/// The absolute path of a fixture, named from `apps/daemon/src` (`devices/fixtures/win32/probe-minipc.txt`), from
/// `apps/daemon/test/fixtures` (`claude/01-init-plain-text.ndjson`), from `apps/daemon` or from the repository.
#[track_caller]
pub fn fixture_path(relative: &str) -> String {
    let places = ["apps/daemon/src", "apps/daemon/test/fixtures", "apps/daemon", "."];
    let found = places.iter().map(|p| path::join(&[REPO, p, relative])).find(|p| sync::exists(p));
    found.unwrap_or_else(|| panic!("no fixture {relative} under {}", path::normalize(REPO)))
}
/// `readFileSync(fixture, "utf8")`.
#[track_caller]
pub fn fixture(relative: &str) -> String {
    sync::read_file_to_string(&fixture_path(relative)).unwrap_or_else(|e| panic!("{e}"))
}
/// `readFileSync(fixture)`.
#[track_caller]
pub fn fixture_bytes(relative: &str) -> Vec<u8> {
    sync::read_file(&fixture_path(relative)).unwrap_or_else(|e| panic!("{e}"))
}

/// `JSON.parse(readFileSync(file, "utf8"))`.
#[track_caller]
pub fn read_json(file: &str) -> Value {
    sync::read_file_to_string(file).and_then(|text| json::parse(&text)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// Writes a test's file, its directories made.
#[track_caller]
pub fn write(path: &str, data: impl AsRef<[u8]>) {
    let made = sync::mkdir(&path::dirname(path), MkdirOptions::RECURSIVE).and_then(|_| sync::write_file(path, data));
    made.unwrap_or_else(|e| panic!("{e}"));
}

/// A directory of the test's own, removed with everything in it when dropped. It derefs to its path.
#[derive(Debug)]
pub struct TempDir(String);
/// `mkdtempSync(join(tmpdir(), prefix))`, and its `rmSync` after the test.
#[track_caller]
pub fn temp_dir(prefix: &str) -> TempDir {
    TempDir(sync::mkdtemp(&path::join(&[&os::tmpdir(), prefix])).unwrap_or_else(|e| panic!("{e}")))
}
impl TempDir {
    /// Its path.
    pub fn path(&self) -> &str {
        &self.0
    }
    /// `join(dir, relative)`.
    pub fn join(&self, relative: &str) -> String {
        path::join(&[&self.0, relative])
    }
    /// Writes a file in it, making the directories on the way; its path.
    #[track_caller]
    pub fn write(&self, relative: &str, data: impl AsRef<[u8]>) -> String {
        let file = self.join(relative);
        write(&file, data);
        file
    }
}
impl Deref for TempDir {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
impl AsRef<std::path::Path> for TempDir {
    fn as_ref(&self) -> &std::path::Path {
        self.0.as_ref()
    }
}
impl std::fmt::Display for TempDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        if sync::rm(&self.0, RmOptions::RECURSIVE_FORCE).is_err() {
            // A test took away its own access to something in it.
            open_up(&self.0);
            let _ = sync::rm(&self.0, RmOptions::RECURSIVE_FORCE);
        }
    }
}
pub(crate) fn open_up(dir: &str) {
    let _ = sync::chmod(dir, 0o700);
    for entry in sync::readdir_types(dir).unwrap_or_default() {
        if entry.is_directory() {
            open_up(&path::join(&[dir, &entry.name]));
        }
    }
}

thread_local!(static ON_FILE_SYNC: RefCell<Option<Rc<dyn Fn(RawFd)>>> = const { RefCell::new(None) });
/// Ends what [`on_file_sync`] started, once dropped.
#[must_use = "the observer ends when this is dropped"]
pub struct FileSyncGuard(());
impl Drop for FileSyncGuard {
    fn drop(&mut self) {
        let _ = ON_FILE_SYNC.try_with(RefCell::take);
    }
}
/// `t.mock.method(FileHandle.prototype, "sync", …)` around the original: on this thread `f` is given the descriptor of every
/// `FileHandle::sync` just before it runs, until the guard is dropped.
pub fn on_file_sync(f: impl Fn(RawFd) + 'static) -> FileSyncGuard {
    ON_FILE_SYNC.set(Some(Rc::new(f)));
    FileSyncGuard(())
}
pub(crate) fn file_syncing(fd: RawFd) {
    if let Some(f) = ON_FILE_SYNC.with_borrow(Clone::clone) {
        f(fd);
    }
}

type FileFault = Rc<dyn Fn(&str, RawFd) -> Option<Error>>;
thread_local!(static FILE_FAULT: RefCell<Option<FileFault>> = const { RefCell::new(None) });
/// Ends what [`fail_file_calls`] started, once dropped.
#[must_use = "the faults end when this is dropped"]
pub struct FileFaultGuard(());
impl Drop for FileFaultGuard {
    fn drop(&mut self) {
        let _ = FILE_FAULT.try_with(RefCell::take);
    }
}
/// `FileHandle.prototype.sync = () => { throw … }` and the like: on this thread every call on a `FileHandle` is first put to `f`,
/// with its name (`"read"`, `"readFile"`, `"write"`, `"writeFile"`, `"fsync"`, …) and descriptor, and fails with the error `f`
/// answers, until the guard is dropped.
pub fn fail_file_calls(f: impl Fn(&str, RawFd) -> Option<Error> + 'static) -> FileFaultGuard {
    FILE_FAULT.set(Some(Rc::new(f)));
    FileFaultGuard(())
}
pub(crate) fn file_call_fault(call: &str, fd: RawFd) -> Result<()> {
    let fault = FILE_FAULT.with_borrow(Clone::clone).and_then(|f| f(call, fd));
    fault.map_or(Ok(()), Err)
}

type FileCallHold = Rc<dyn Fn(&str, RawFd) -> LocalBoxFuture<'static, Result<()>>>;
thread_local!(static FILE_CALL_HOLD: RefCell<Option<FileCallHold>> = const { RefCell::new(None) });
/// Ends what [`hold_file_calls`] started, once dropped.
#[must_use = "the hold ends when this is dropped"]
pub struct FileCallHoldGuard(());
impl Drop for FileCallHoldGuard {
    fn drop(&mut self) {
        let _ = FILE_CALL_HOLD.try_with(RefCell::take);
    }
}
/// `t.mock.method(FileHandle.prototype, "read", async function () { await …; return read.apply(this, arguments) })` and the like: on
/// this thread every call on a `FileHandle` but `readFile` and `writeFile` first waits for what `f` answers for its name (as
/// [`fail_file_calls`] names them) and descriptor, and fails when that fails, until the guard is dropped. `f` may use files itself:
/// it is then asked about those calls too.
pub fn hold_file_calls(f: impl Fn(&str, RawFd) -> LocalBoxFuture<'static, Result<()>> + 'static) -> FileCallHoldGuard {
    FILE_CALL_HOLD.set(Some(Rc::new(f)));
    FileCallHoldGuard(())
}
pub(crate) async fn file_call_held(call: &str, fd: RawFd) -> Result<()> {
    let held = FILE_CALL_HOLD.with_borrow(Clone::clone).map(|f| f(call, fd));
    match held {
        Some(held) => held.await,
        None => Ok(()),
    }
}

type FileWriteHold = Rc<dyn Fn(&str, &[u8]) -> LocalBoxFuture<'static, Result<()>>>;
thread_local!(static FILE_WRITE_HOLD: RefCell<Option<FileWriteHold>> = const { RefCell::new(None) });
/// Ends what [`hold_file_writes`] started, once dropped.
#[must_use = "the hold ends when this is dropped"]
pub struct FileWriteHoldGuard(());
impl Drop for FileWriteHoldGuard {
    fn drop(&mut self) {
        let _ = FILE_WRITE_HOLD.try_with(RefCell::take);
    }
}
/// `t.mock.method(fs, "writeFile", async (...args) => { await …; return original(...args) })`: on this thread every `fs::write_file*(path)` and
/// `fs::append_file*(path)` first waits for what `f` answers for its path and data, and fails when that fails, until the guard is dropped. A write
/// already waiting then still waits.
pub fn hold_file_writes(f: impl Fn(&str, &[u8]) -> LocalBoxFuture<'static, Result<()>> + 'static) -> FileWriteHoldGuard {
    FILE_WRITE_HOLD.set(Some(Rc::new(f)));
    FileWriteHoldGuard(())
}
pub(crate) async fn file_write_held(path: &str, data: &[u8]) -> Result<()> {
    let held = FILE_WRITE_HOLD.with_borrow(Clone::clone).map(|f| f(path, data));
    match held {
        Some(held) => held.await,
        None => Ok(()),
    }
}

type FileReadObserver = Rc<dyn Fn(&str, usize)>;
thread_local!(static ON_FILE_READ: RefCell<Option<FileReadObserver>> = const { RefCell::new(None) });
/// Ends what [`on_file_read`] started, once dropped.
#[must_use = "the observer ends when this is dropped"]
pub struct FileReadGuard(());
impl Drop for FileReadGuard {
    fn drop(&mut self) {
        let _ = ON_FILE_READ.try_with(RefCell::take);
    }
}
/// `t.mock.method(fs.promises, "readFile" | "open", …)` around the originals, counting: on this thread `f` is given the path and the bytes read of
/// every `fs::read_file*(path)` and every `FileHandle::read` and `read_up_to` that succeeds, until the guard is dropped. A handle's path is the one
/// the system knows its file by.
pub fn on_file_read(f: impl Fn(&str, usize) + 'static) -> FileReadGuard {
    ON_FILE_READ.set(Some(Rc::new(f)));
    FileReadGuard(())
}
pub(crate) fn file_read(path: &str, bytes: usize) {
    if let Some(f) = ON_FILE_READ.with_borrow(Clone::clone) {
        f(path, bytes);
    }
}
#[cfg(not(target_os = "macos"))]
fn path_of(fd: RawFd) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?;
    Some(path.to_string_lossy().into_owned())
}
#[cfg(target_os = "macos")]
fn path_of(fd: RawFd) -> Option<String> {
    let mut path = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes, a NUL at their end.
    let done = unsafe { libc::fcntl(fd, libc::F_GETPATH, path.as_mut_ptr()) };
    let path = std::ffi::CStr::from_bytes_until_nul(&path).ok().filter(|_| done != -1)?;
    Some(path.to_string_lossy().into_owned())
}
/// [`file_read`] of an open file.
pub(crate) fn handle_read(fd: RawFd, bytes: usize) {
    if ON_FILE_READ.with_borrow(Option::is_some)
        && let Some(path) = path_of(fd)
    {
        file_read(&path, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixtures_are_found_from_each_place() {
        assert!(fixture("claude/01-init-plain-text.ndjson").starts_with('{'));
        assert!(fixture_bytes("desktops/__fixtures__/tone-440hz-200ms.opus.ogg").starts_with(b"OggS"));
        assert!(fixture("packages/config/package.json").contains("@orquester/config"));
    }
    #[test]
    fn a_temp_dir_goes_with_its_guard() {
        let dir = temp_dir("rt-fs-guard-");
        let file = dir.write("a/b/c", "x");
        assert_eq!(file, format!("{dir}/a/b/c"));
        sync::symlink(&fixture_path("claude"), &dir.join("link")).unwrap();
        sync::chmod(&dir.join("a/b"), 0).unwrap();
        let path = dir.path().to_owned();
        drop(dir);
        assert!(!sync::exists(&path));
        assert!(sync::exists(&fixture_path("claude")), "a link in it is not followed");
    }
    #[test]
    fn file_calls_fail_while_the_guard_lives() {
        rt_core::runtime::run_test(false, async {
            let dir = temp_dir("rt-fs-fault-");
            let handle = crate::fs::open(&dir.join("a"), "w").await.unwrap();
            let guard = fail_file_calls(|call, _| (call == "fsync").then(|| Error::new("EIO: fsync failed").with_code("EIO")));
            handle.write_file("x").await.unwrap();
            assert_eq!(handle.sync().await.unwrap_err().code(), Some("EIO"));
            drop(guard);
            handle.sync().await.unwrap();
            handle.close().await.unwrap();
        });
    }
    #[test]
    fn a_held_file_call_waits_then_runs_or_fails() {
        rt_core::runtime::run_test(false, async {
            let dir = temp_dir("rt-fs-hold-");
            let handle = crate::fs::open(&dir.write("a", "text"), "r").await.unwrap();
            let gate = rt_core::Deferred::<Result<()>>::new();
            let held = gate.promise();
            let guard = hold_file_calls(move |call, _| {
                let held = (call == "read").then(|| held.clone());
                Box::pin(async move { if let Some(held) = held { held.await } else { Ok(()) } })
            });
            let reading = rt_core::spawn({
                let handle = handle.clone();
                async move { handle.read_up_to(4, Some(0)).await }
            });
            handle.stat().await.unwrap();
            assert!(!reading.is_settled());
            gate.resolve(Err(Error::new("EIO: i/o error, read").with_code("EIO")));
            assert_eq!(reading.await.unwrap_err().code(), Some("EIO"));
            drop(guard);
            assert_eq!(handle.read_up_to(4, Some(0)).await.unwrap(), b"text");
            handle.close().await.unwrap();
        });
    }
    #[test]
    fn file_writes_wait_while_the_guard_lives() {
        rt_core::runtime::run_test(false, async {
            let dir = temp_dir("rt-fs-write-hold-");
            let (seen, gate) = (Rc::new(RefCell::new(Vec::new())), rt_core::Deferred::<()>::new());
            let guard = hold_file_writes({
                let (seen, gate) = (seen.clone(), gate.clone());
                move |path, data| {
                    seen.borrow_mut().push((path.to_owned(), data.to_vec()));
                    let gate = gate.clone();
                    Box::pin(async move {
                        gate.promise().await;
                        Ok(())
                    })
                }
            });
            let file = dir.join("held");
            let write = rt_core::spawn({
                let file = file.clone();
                async move { crate::fs::write_file(&file, "x").await }
            });
            assert_eq!(*seen.borrow(), [(file.clone(), b"x".to_vec())]);
            drop(guard);
            crate::fs::write_file(&dir.join("free"), "y").await.unwrap();
            assert!(!sync::exists(&file), "a write already waiting still waits");
            gate.resolve(());
            write.await.unwrap();
            assert_eq!(sync::read_file_to_string(&file).unwrap(), "x");
        });
    }
    #[test]
    fn file_syncs_are_observed_while_the_guard_lives() {
        rt_core::runtime::run_test(false, async {
            let dir = temp_dir("rt-fs-sync-");
            let handle = crate::fs::open(&dir.join("a"), "w").await.unwrap();
            let seen = Rc::new(RefCell::new(vec![]));
            let log = seen.clone();
            let guard = on_file_sync(move |fd| log.borrow_mut().push(fd));
            handle.sync().await.unwrap();
            drop(guard);
            handle.sync().await.unwrap();
            assert_eq!(*seen.borrow(), [handle.fd()]);
            handle.close().await.unwrap();
        });
    }
    #[test]
    fn reads_are_observed_with_their_path_while_the_guard_lives() {
        rt_core::runtime::run_test(false, async {
            let dir = temp_dir("rt-fs-read-");
            // A handle's reads carry the real path, and macOS's own temp directory is behind a link.
            let path = sync::realpath(&dir.write("a", "ñandú")).unwrap();
            let seen = Rc::new(RefCell::new(vec![]));
            let log = seen.clone();
            let guard = on_file_read(move |path, bytes| log.borrow_mut().push((path.to_owned(), bytes)));
            crate::fs::read_file_to_string(&path).await.unwrap();
            crate::fs::read_file(&path).await.unwrap();
            crate::fs::read_file(&dir.join("absent")).await.unwrap_err();
            let handle = crate::fs::open(&path, "r").await.unwrap();
            handle.read_up_to(3, Some(0)).await.unwrap();
            handle.read(&mut [0; 10], Some(3)).await.unwrap();
            drop(guard);
            handle.read_up_to(3, Some(0)).await.unwrap();
            handle.close().await.unwrap();
            assert_eq!(*seen.borrow(), [7, 7, 3, 4].map(|bytes| (path.clone(), bytes)));
        });
    }
}
