//! Port of apps/daemon/src/secret-files/test-fakes.ts
//!
//! In-memory fakes for the secret-files service tests (`service_test`, and `routes_test` in `orq-root-7`): a vault store, a clone
//! filesystem with watchers, hand-fired timers, the plugin switch and the project listing. Nothing touches the disk, git or the
//! clock. The service uses its real pure helpers.
use super::service::{
    SecretFilesDirIdentityFn, SecretFilesFileOps, SecretFilesProject, SecretFilesService, SecretFilesServiceOptions, SecretFilesTimerHandle,
    SecretFilesTimers, SecretFilesWatchChange, SecretFilesWatchFailure, SecretFilesWatchFn, SecretFilesWatchHandle, SecretVaultStoreLike,
};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::SecretFilesChangedPayload;
use orq_secret_files_1::secret_files::files::{CloneFileRead, CloneFileRefusal, WriteCloneFileOptions};
use orq_secret_files_1::secret_files::vault_store::{VaultMutate, VaultRecord};
use rt::abort::AbortSignal;
use rt::{Promise, crypto};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The content's sha256, hex.
pub fn sha(content: impl AsRef<[u8]>) -> String {
    crypto::sha256_hex(content)
}
/// The text's UTF-8 bytes.
pub fn bytes(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}
/// The bytes as UTF-8 text.
pub fn text(content: &[u8]) -> String {
    String::from_utf8_lossy(content).into_owned()
}

// Store

/// The vault store in memory.
pub struct FakeVaultStore {
    /// False: every `update` fails.
    pub writable: Cell<bool>,
    /// By `<workspace>\0<repo key>`.
    pub records: RefCell<IndexMap<String, VaultRecord>>,
    /// By sha256.
    pub blobs: RefCell<IndexMap<String, Vec<u8>>>,
    /// Updates that changed something.
    pub updates: Cell<usize>,
    /// Version ids handed out.
    counter: Cell<i64>,
    /// Seconds since 2026-10-19T12:00:00Z; every stamp is one more.
    clock: Cell<i64>,
}
impl FakeVaultStore {
    /// Empty and writable.
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            writable: Cell::new(true),
            records: RefCell::default(),
            blobs: RefCell::default(),
            updates: Cell::new(0),
            counter: Cell::new(0),
            clock: Cell::new(0),
        })
    }
}
#[async_trait(?Send)]
impl SecretVaultStoreLike for FakeVaultStore {
    fn writable(&self) -> bool {
        self.writable.get()
    }
    fn list(&self) -> Vec<VaultRecord> {
        self.records.borrow().values().cloned().collect()
    }
    fn get(&self, workspace: &str, repo_key: &str) -> Option<VaultRecord> {
        self.records.borrow().get(&format!("{workspace}\0{repo_key}")).cloned()
    }
    fn update(self: Rc<Self>, workspace: &str, repo_key: &str, mutate: VaultMutate) -> Promise<rt::Result<Option<VaultRecord>>> {
        todo!()
    }
    async fn read_content(&self, sha256: &str) -> rt::Result<Vec<u8>> {
        todo!()
    }
}

// Clone filesystem + watchers

/// One file of [`FakeFs`].
#[derive(Clone, Debug, PartialEq)]
pub struct FakeFile {
    pub content: Vec<u8>,
    pub mode: u32,
    pub mtime_ms: f64,
}

/// One watch opened on [`FakeFs`]; also its own handle.
pub struct FakeWatch {
    pub dir: String,
    pub on_change: SecretFilesWatchChange,
    pub on_error: SecretFilesWatchFailure,
    pub closed: Cell<bool>,
}
impl SecretFilesWatchHandle for FakeWatch {
    fn close(&self) {
        self.closed.set(true);
    }
}

/// One `write_clone_file` that landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeWrite {
    pub path: String,
    pub mode: Option<u32>,
    pub options: WriteCloneFileOptions,
}

/// The options of [`FakeFs::put`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FakePutOptions {
    /// 0644 when `None`.
    pub mode: Option<u32>,
    /// The fake's own clock when `None`.
    pub mtime_ms: Option<f64>,
    pub notify: bool,
}

/// The options of [`FakeFs::remove`] and [`FakeFs::rmdir`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FakeRemoveOptions {
    pub notify: bool,
}

/// The clones' filesystem and git in memory: it is the service's [`SecretFilesFileOps`] ([`Self::ops`]), watch and dir identity.
pub struct FakeFs {
    /// Absolute path → file.
    pub files: RefCell<IndexMap<String, FakeFile>>,
    pub dirs: RefCell<IndexSet<String>>,
    /// Absolute path → refusal `read_clone_file` reports.
    pub refusals: RefCell<IndexMap<String, CloneFileRefusal>>,
    /// Clone root → paths git tracks there.
    pub tracked: RefCell<IndexMap<String, IndexSet<String>>>,
    /// Clone roots where every git call fails.
    pub git_fails: RefCell<IndexSet<String>>,
    /// When set, git calls hang until their signal aborts (then fail).
    pub git_hangs: Cell<bool>,
    pub git_signals: RefCell<Vec<AbortSignal>>,
    pub writes: RefCell<Vec<FakeWrite>>,
    pub watches: RefCell<Vec<Rc<FakeWatch>>>,
    /// Called with the absolute path at each `read_clone_file`.
    pub on_read: RefCell<Option<Rc<dyn Fn(&str)>>>,
    /// Called with the absolute path right before each write lands.
    pub on_before_write: RefCell<Option<Rc<dyn Fn(&str)>>>,
    pub git_calls: Cell<usize>,
    mtime: Cell<f64>,
    /// Directory → identity; a directory removed and made again gets a new one (another inode).
    dir_ids: RefCell<IndexMap<String, u64>>,
    next_dir_id: Cell<u64>,
}
impl FakeFs {
    /// Empty.
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            files: RefCell::default(),
            dirs: RefCell::default(),
            refusals: RefCell::default(),
            tracked: RefCell::default(),
            git_fails: RefCell::default(),
            git_hangs: Cell::new(false),
            git_signals: RefCell::default(),
            writes: RefCell::default(),
            watches: RefCell::default(),
            on_read: RefCell::default(),
            on_before_write: RefCell::default(),
            git_calls: Cell::new(0),
            mtime: Cell::new(1_000_000.0),
            dir_ids: RefCell::default(),
            next_dir_id: Cell::new(1),
        })
    }

    /// Make a directory and every parent it lacks.
    pub fn mkdir(&self, path: &str) {
        todo!()
    }

    /// Remove a directory and everything under it (with `notify`, its parent's watches see it).
    pub fn rmdir(&self, path: &str, options: FakeRemoveOptions) {
        todo!()
    }

    /// TS's `dirIdentity`, for the service's options.
    pub fn dir_identity(self: &Rc<Self>) -> SecretFilesDirIdentityFn {
        todo!()
    }

    /// Put a file (as a user would): no watcher event unless `notify`.
    pub fn put(&self, path: &str, content: &str, options: FakePutOptions) {
        todo!()
    }

    /// Remove a file: no watcher event unless `notify`.
    pub fn remove(&self, path: &str, options: FakeRemoveOptions) {
        todo!()
    }

    /// A file's text.
    pub fn read(&self, path: &str) -> Option<String> {
        self.files.borrow().get(path).map(|file| text(&file.content))
    }

    /// A file's permission bits.
    pub fn mode(&self, path: &str) -> Option<u32> {
        self.files.borrow().get(path).map(|file| file.mode)
    }

    /// Fire every open watch on `path`'s directory with its name.
    pub fn emit(&self, path: &str) {
        todo!()
    }

    /// The watches not closed yet.
    pub fn open_watches(&self) -> Vec<Rc<FakeWatch>> {
        self.watches.borrow().iter().filter(|watch| !watch.closed.get()).cloned().collect()
    }

    /// TS's `watch`, for the service's options: ENOENT for a directory that isn't there.
    pub fn watch(self: &Rc<Self>) -> SecretFilesWatchFn {
        todo!()
    }

    /// TS's `ops`, for the service's options.
    pub fn ops(self: &Rc<Self>) -> Rc<dyn SecretFilesFileOps> {
        self.clone()
    }
}
#[async_trait(?Send)]
impl SecretFilesFileOps for FakeFs {
    async fn read_clone_file(&self, clone_root: &str, rel_path: &str) -> rt::Result<CloneFileRead> {
        todo!()
    }
    async fn write_clone_file(&self, clone_root: &str, rel_path: &str, content: &[u8], mode: Option<u32>, options: WriteCloneFileOptions) -> rt::Result<()> {
        todo!()
    }
    async fn scan_candidates(&self, clone_root: &str, signal: Option<AbortSignal>) -> rt::Result<Vec<String>> {
        todo!()
    }
    async fn tracked_paths(&self, clone_root: &str, rel_paths: &[String], signal: Option<AbortSignal>) -> rt::Result<IndexSet<String>> {
        todo!()
    }
}

// Timers

/// `FakeTimer["kind"]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FakeTimerKind {
    Timeout,
    Interval,
}

/// One timer of [`FakeTimers`]; an `Rc` of it is its handle.
pub struct FakeTimer {
    pub f: Rc<dyn Fn()>,
    pub ms: i64,
    pub kind: FakeTimerKind,
    pub active: Cell<bool>,
}

/// Timers a test fires by hand.
#[derive(Default)]
pub struct FakeTimers {
    /// Every timer ever set.
    pub timers: RefCell<Vec<Rc<FakeTimer>>>,
}
impl FakeTimers {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    fn add(&self, f: Rc<dyn Fn()>, ms: i64, kind: FakeTimerKind) -> SecretFilesTimerHandle {
        let timer = Rc::new(FakeTimer { f, ms, kind, active: Cell::new(true) });
        self.timers.borrow_mut().push(timer.clone());
        timer
    }

    /// The active timers of `kind` (only those of `ms`, when given), oldest first.
    pub fn pending(&self, kind: FakeTimerKind, ms: Option<i64>) -> Vec<Rc<FakeTimer>> {
        let wanted = |timer: &&Rc<FakeTimer>| timer.active.get() && timer.kind == kind && ms.is_none_or(|ms| timer.ms == ms);
        self.timers.borrow().iter().filter(wanted).cloned().collect()
    }

    /// Fire every pending timeout (only those of `ms`, when given); each fires once. How many fired.
    pub fn fire_timeouts(&self, ms: Option<i64>) -> usize {
        let due = self.pending(FakeTimerKind::Timeout, ms);
        for timer in &due {
            timer.active.set(false);
            (timer.f)();
        }
        due.len()
    }

    /// Fire every active interval once. How many fired.
    pub fn fire_intervals(&self) -> usize {
        let due = self.pending(FakeTimerKind::Interval, None);
        for timer in &due {
            (timer.f)();
        }
        due.len()
    }
}
fn deactivate(handle: &SecretFilesTimerHandle) {
    if let Some(timer) = handle.downcast_ref::<FakeTimer>() {
        timer.active.set(false);
    }
}
impl SecretFilesTimers for FakeTimers {
    fn set_timeout(&self, f: Rc<dyn Fn()>, ms: i64) -> SecretFilesTimerHandle {
        self.add(f, ms, FakeTimerKind::Timeout)
    }
    fn clear_timeout(&self, handle: &SecretFilesTimerHandle) {
        deactivate(handle);
    }
    fn set_interval(&self, f: Rc<dyn Fn()>, ms: i64) -> SecretFilesTimerHandle {
        self.add(f, ms, FakeTimerKind::Interval)
    }
    fn clear_interval(&self, handle: &SecretFilesTimerHandle) {
        deactivate(handle);
    }
}

// Harness

pub const WS: &str = "acme";
pub const REPO: &str = "github.com/acme/engine";

/// The root of the clone `name` in [`WS`].
pub fn root(name: &str) -> String {
    root_in(name, WS)
}
/// `root(name, workspace)`.
pub fn root_in(name: &str, workspace: &str) -> String {
    format!("/ws/{workspace}/{name}")
}

/// The plugin switch.
#[derive(Default)]
pub struct FakePlugin {
    pub enabled: Cell<bool>,
    /// Who [`Self::set`] tells, by a running number.
    listeners: RefCell<IndexMap<u64, Rc<dyn Fn(bool)>>>,
    next_listener: Cell<u64>,
}
impl FakePlugin {
    /// Switch it and tell the service.
    pub fn set(&self, enabled: bool) {
        self.enabled.set(enabled);
        let listeners: Vec<_> = self.listeners.borrow().values().cloned().collect();
        for listener in listeners {
            listener(enabled);
        }
    }
}

/// The options of [`Harness::clone`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HarnessCloneOptions {
    /// [`WS`] when `None`.
    pub workspace: Option<String>,
    /// [`REPO`] when `None`; "" for a project without one.
    pub repo_key: Option<String>,
    pub is_archived: bool,
}

/// The service over the fakes, started and idle.
pub struct Harness {
    pub service: Rc<SecretFilesService>,
    pub store: Rc<FakeVaultStore>,
    pub fs: Rc<FakeFs>,
    pub timers: Rc<FakeTimers>,
    pub projects: Rc<RefCell<Vec<SecretFilesProject>>>,
    pub events: Rc<RefCell<Vec<SecretFilesChangedPayload>>>,
    pub logs: Rc<RefCell<Vec<String>>>,
    pub plugin: Rc<FakePlugin>,
}
impl Harness {
    /// Add a clone of [`REPO`] (its root dir exists). Its path.
    pub fn clone(&self, name: &str, options: HarnessCloneOptions) -> String {
        todo!()
    }
    /// Wait until the service is idle.
    pub async fn settle(&self) {
        self.service.idle().await;
    }
}

/// The argument of [`make_harness`].
#[derive(Default)]
pub struct HarnessOptions {
    /// The plugin at the start; on when `None`.
    pub enabled: Option<bool>,
    /// Changes the options the harness made before the service gets them.
    pub overrides: Option<Box<dyn FnOnce(&mut SecretFilesServiceOptions)>>,
}

/// Build the fakes and start the service over them.
pub async fn make_harness(options: HarnessOptions) -> Harness {
    todo!()
}
