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
use orq_api_5::api_pkg::{SECRET_FILE_HISTORY_MAX, SecretFileUpdatedBy, SecretFilesChangedPayload, is_conventional_secret_file_name};
use orq_secret_files_1::secret_files::files::{CloneFileError, CloneFileRead, CloneFileRefusal, WriteCloneFileOptions};
use orq_secret_files_1::secret_files::vault_store::{
    SecretVaultStoreError, SecretVaultStoreErrorCode, VaultFileVersion, VaultMutate, VaultRecord, VaultTransaction, copy_updated_by,
};
use rt::abort::{AbortSignal, node_abort_error};
use rt::console::Logger;
use rt::date::{self, Date};
use rt::events::Subscription;
use rt::json::{self, Value};
use rt::{Promise, crypto, path, sort, spawn};
use serde_json::json;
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

    fn stamp(&self) -> String {
        self.clock.set(self.clock.get() + 1);
        date::iso(date::utc(2026, 9, 19, 12, 0, self.clock.get(), 0))
    }

    async fn update_now(self: Rc<Self>, workspace: String, repo_key: String, mutate: VaultMutate) -> rt::Result<Option<VaultRecord>> {
        if !self.writable.get() {
            return Err(SecretVaultStoreError::new(SecretVaultStoreErrorCode::SecretFilesUnavailable, "read-only").into());
        }
        let key = format!("{workspace}\0{repo_key}");
        let current = self.records.borrow().get(&key).cloned();
        let Some(mut record) = mutate(current.clone(), Rc::new(FakeTransaction(self.clone()))).await? else {
            if current.is_some() {
                self.records.borrow_mut().shift_remove(&key);
                self.updates.set(self.updates.get() + 1);
            }
            return Ok(None);
        };
        for file in record.files.iter_mut().chain(record.retired.iter_mut().flatten()) {
            file.versions.truncate(SECRET_FILE_HISTORY_MAX);
        }
        let unstamped = |record: &VaultRecord| json::stringify(&VaultRecord { updated_at: String::new(), ..record.clone() });
        if current.as_ref().is_some_and(|current| unstamped(current) == unstamped(&record)) {
            return Ok(current);
        }
        record.created_at = current.map_or_else(|| self.stamp(), |current| current.created_at);
        record.updated_at = self.stamp();
        self.records.borrow_mut().insert(key, record.clone());
        self.updates.set(self.updates.get() + 1);
        Ok(Some(record))
    }
}

/// The transaction of one [`FakeVaultStore`] update.
struct FakeTransaction(Rc<FakeVaultStore>);
#[async_trait(?Send)]
impl VaultTransaction for FakeTransaction {
    async fn put_content(&self, content: &[u8], updated_by: &SecretFileUpdatedBy) -> rt::Result<VaultFileVersion> {
        let store = &self.0;
        let sha256 = sha(content);
        store.blobs.borrow_mut().insert(sha256.clone(), content.to_vec());
        store.counter.set(store.counter.get() + 1);
        Ok(VaultFileVersion {
            id: format!("v_{:08}", store.counter.get()),
            sha256,
            updated_at: store.stamp(),
            updated_by: copy_updated_by(updated_by),
            extra: json::Map::new(),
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
        spawn(self.update_now(workspace.into(), repo_key.into(), mutate))
    }
    async fn read_content(&self, sha256: &str) -> rt::Result<Vec<u8>> {
        let blob = self.blobs.borrow().get(sha256).cloned();
        blob.ok_or_else(|| SecretVaultStoreError::new(SecretVaultStoreErrorCode::SecretFilesError, "gone").into())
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
    /// Absolute path → message of the EIO error a write there fails with.
    pub write_fails: RefCell<IndexMap<String, String>>,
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
            write_fails: RefCell::default(),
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
        let mut dir = path.to_string();
        while dir != "/" && dir != "." {
            self.dirs.borrow_mut().insert(dir.clone());
            self.dir_ids.borrow_mut().entry(dir.clone()).or_insert_with(|| self.next_dir_id.replace(self.next_dir_id.get() + 1));
            dir = path::dirname(&dir);
        }
    }

    /// Remove a directory and everything under it (with `notify`, its parent's watches see it).
    pub fn rmdir(&self, path: &str, options: FakeRemoveOptions) {
        let below = format!("{path}/");
        let gone = |dir: &str| dir == path || dir.starts_with(&below);
        self.dirs.borrow_mut().retain(|dir| !gone(dir));
        self.dir_ids.borrow_mut().retain(|dir, _| !gone(dir));
        self.files.borrow_mut().retain(|file, _| !file.starts_with(&below));
        if options.notify {
            self.emit(path);
        }
    }

    /// TS's `dirIdentity`, for the service's options.
    pub fn dir_identity(self: &Rc<Self>) -> SecretFilesDirIdentityFn {
        let fs = self.clone();
        Rc::new(move |dir| {
            let fs = fs.clone();
            Box::pin(async move {
                let id = fs.dir_ids.borrow().get(&dir).copied();
                id.filter(|_| fs.dirs.borrow().contains(&dir)).map(|id| format!("dir-{id}"))
            })
        })
    }

    async fn git(&self, clone_root: &str, signal: Option<AbortSignal>) -> rt::Result<()> {
        self.git_calls.set(self.git_calls.get() + 1);
        if let Some(signal) = &signal {
            self.git_signals.borrow_mut().push(signal.clone());
        }
        if self.git_hangs.get() {
            signal.unwrap_or_else(AbortSignal::never).wait().await;
            return Err(node_abort_error(None));
        }
        if self.git_fails.borrow().contains(clone_root) {
            return Err(rt::Error::new("fatal: failed").with_code("EGIT"));
        }
        Ok(())
    }

    fn next_mtime(&self) -> f64 {
        self.mtime.set(self.mtime.get() + 1000.0);
        self.mtime.get()
    }

    /// Put a file (as a user would): no watcher event unless `notify`.
    pub fn put(&self, path: &str, content: &str, options: FakePutOptions) {
        self.mkdir(&path::dirname(path));
        let mtime_ms = self.next_mtime();
        let file = FakeFile { content: bytes(content), mode: options.mode.unwrap_or(0o644), mtime_ms: options.mtime_ms.unwrap_or(mtime_ms) };
        self.files.borrow_mut().insert(path.into(), file);
        if options.notify {
            self.emit(path);
        }
    }

    /// Remove a file: no watcher event unless `notify`.
    pub fn remove(&self, path: &str, options: FakeRemoveOptions) {
        self.files.borrow_mut().shift_remove(path);
        if options.notify {
            self.emit(path);
        }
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
        let (dir, name) = (path::dirname(path), path::basename(path));
        let watches = self.watches.borrow().clone();
        for watch in watches {
            if !watch.closed.get() && watch.dir == dir {
                (watch.on_change)(Some(&name));
            }
        }
    }

    /// The watches not closed yet.
    pub fn open_watches(&self) -> Vec<Rc<FakeWatch>> {
        self.watches.borrow().iter().filter(|watch| !watch.closed.get()).cloned().collect()
    }

    /// TS's `watch`, for the service's options: ENOENT for a directory that isn't there.
    pub fn watch(self: &Rc<Self>) -> SecretFilesWatchFn {
        let fs = self.clone();
        Rc::new(move |dir, on_change, on_error| {
            if !fs.dirs.borrow().contains(dir) {
                return Err(rt::Error::new("ENOENT").with_code("ENOENT"));
            }
            let entry = Rc::new(FakeWatch { dir: dir.into(), on_change, on_error, closed: Cell::new(false) });
            fs.watches.borrow_mut().push(entry.clone());
            Ok(entry)
        })
    }

    /// TS's `ops`, for the service's options.
    pub fn ops(self: &Rc<Self>) -> Rc<dyn SecretFilesFileOps> {
        self.clone()
    }
}
#[async_trait(?Send)]
impl SecretFilesFileOps for FakeFs {
    async fn read_clone_file(&self, clone_root: &str, rel_path: &str) -> rt::Result<CloneFileRead> {
        let abs = path::join(&[clone_root, rel_path]);
        let on_read = self.on_read.borrow().clone();
        if let Some(on_read) = on_read {
            on_read(&abs);
        }
        if let Some(refusal) = self.refusals.borrow().get(&abs).copied() {
            return Ok(CloneFileRead::Refused { refusal });
        }
        let Some(file) = self.files.borrow().get(&abs).cloned() else {
            return Ok(CloneFileRead::Missing { parent_exists: self.dirs.borrow().contains(&path::dirname(&abs)) });
        };
        Ok(CloneFileRead::File { content: file.content, mode: file.mode, mtime_ms: file.mtime_ms })
    }
    async fn write_clone_file(&self, clone_root: &str, rel_path: &str, content: &[u8], mode: Option<u32>, options: WriteCloneFileOptions) -> rt::Result<()> {
        let abs = path::join(&[clone_root, rel_path]);
        if let Some(refusal) = self.refusals.borrow().get(&abs).copied() {
            return Err(CloneFileError::refused("refused", refusal).into());
        }
        if !self.dirs.borrow().contains(&path::dirname(&abs)) {
            return Err(CloneFileError::parent_missing("no parent").into());
        }
        if let Some(message) = self.write_fails.borrow().get(&abs) {
            return Err(rt::Error::new(message.clone()).with_code("EIO"));
        }
        let on_before_write = self.on_before_write.borrow().clone();
        if let Some(on_before_write) = on_before_write {
            on_before_write(&abs);
        }
        if options.create_only && self.files.borrow().contains_key(&abs) {
            return Err(CloneFileError::exists("exists").into());
        }
        let file = FakeFile { content: content.to_vec(), mode: mode.unwrap_or(0o600), mtime_ms: self.next_mtime() };
        self.files.borrow_mut().insert(abs.clone(), file);
        self.writes.borrow_mut().push(FakeWrite { path: abs.clone(), mode, options });
        // The atomic rename shows up on the directory watch, like the real one.
        self.emit(&abs);
        Ok(())
    }
    async fn scan_candidates(&self, clone_root: &str, signal: Option<AbortSignal>) -> rt::Result<Vec<String>> {
        self.git(clone_root, signal).await?;
        let tracked = self.tracked.borrow().get(clone_root).cloned().unwrap_or_default();
        let files = self.files.borrow();
        let below = files.keys().filter_map(|path| path.strip_prefix(clone_root)?.strip_prefix('/'));
        let found = below.filter(|rel| is_conventional_secret_file_name(&path::basename(rel)) && !tracked.contains(*rel));
        let mut found: Vec<String> = found.map(str::to_string).collect();
        sort::sort(&mut found);
        Ok(found)
    }
    async fn tracked_paths(&self, clone_root: &str, rel_paths: &[String], signal: Option<AbortSignal>) -> rt::Result<IndexSet<String>> {
        if rel_paths.is_empty() {
            return Ok(IndexSet::new());
        }
        self.git(clone_root, signal).await?;
        let tracked = self.tracked.borrow().get(clone_root).cloned().unwrap_or_default();
        Ok(rel_paths.iter().filter(|path| tracked.contains(*path)).cloned().collect())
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

/// `{ workspace: WS, repoKey: REPO, …fields }`.
pub fn of_vault(fields: Value) -> Value {
    json::with(json!({ "workspace": WS, "repoKey": REPO }), fields)
}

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
    /// Call `listener` at each [`Self::set`], until the subscription is off.
    fn on_change(self: &Rc<Self>, listener: Rc<dyn Fn(bool)>) -> Subscription {
        let id = self.next_listener.replace(self.next_listener.get() + 1);
        self.listeners.borrow_mut().insert(id, listener);
        let plugin = self.clone();
        Subscription::new(move || {
            plugin.listeners.borrow_mut().shift_remove(&id);
        })
    }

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
        let workspace = options.workspace.unwrap_or_else(|| WS.into());
        let path = root_in(name, &workspace);
        self.fs.mkdir(&path);
        self.projects.borrow_mut().push(SecretFilesProject {
            workspace,
            name: name.into(),
            path: path.clone(),
            repo_key: Some(options.repo_key.unwrap_or_else(|| REPO.into())).filter(|key| !key.is_empty()),
            is_archived: options.is_archived.then_some(true),
        });
        path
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
    let (store, fs, timers) = (FakeVaultStore::new(), FakeFs::new(), FakeTimers::new());
    let projects = Rc::new(RefCell::new(Vec::<SecretFilesProject>::new()));
    let events = Rc::new(RefCell::new(Vec::new()));
    let logs = Rc::new(RefCell::new(Vec::new()));
    let plugin = Rc::new(FakePlugin::default());
    plugin.enabled.set(options.enabled.unwrap_or(true));
    let mut service_options = SecretFilesServiceOptions::new(
        store.clone(),
        {
            let projects = projects.clone();
            Rc::new(move || {
                let projects = projects.borrow().clone();
                Box::pin(async move { Ok(projects) })
            })
        },
        {
            let plugin = plugin.clone();
            Rc::new(move || {
                let enabled = plugin.enabled.get();
                Box::pin(async move { Ok(enabled) })
            })
        },
        {
            let plugin = plugin.clone();
            Rc::new(move |listener| plugin.on_change(listener))
        },
        {
            let events = events.clone();
            Rc::new(move |payload| {
                events.borrow_mut().push(payload);
                Ok(())
            })
        },
    );
    service_options.files = Some(fs.ops());
    service_options.watch = Some(fs.watch());
    service_options.dir_identity = Some(fs.dir_identity());
    service_options.timers = Some(timers.clone());
    service_options.realpath = Some(Rc::new(|path| Box::pin(async move { Ok(path.trim_end_matches('/').replacen("/alias/", "/ws/", 1)) })));
    service_options.now = Some(Rc::new(|| Date::from_ms(date::utc(2026, 9, 19, 12, 0, 0, 0))));
    service_options.logger = Some(Rc::new(FakeLogger(logs.clone())));
    if let Some(overrides) = options.overrides {
        overrides(&mut service_options);
    }
    let service = SecretFilesService::new(service_options);
    service.start().await;
    service.idle().await;
    Harness { service, store, fs, timers, projects, events, logs, plugin }
}

/// Every warning and error, in [`Harness::logs`].
struct FakeLogger(Rc<RefCell<Vec<String>>>);
impl Logger for FakeLogger {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}
