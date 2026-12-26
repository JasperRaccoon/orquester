//! Port of apps/daemon/src/secret-files/service.ts
//!
//! The secret-files sync engine (spec docs/superpowers/specs/2026-10-19-secret-files-plugin-design.md §3–§6): one vault per
//! (workspace, repoKey), the per-clone file states of §4, the automatic copy / update actions, Push / Reset, the setup scan, the
//! watchers and the reconcile pass.
//!
//! Invariants:
//!
//! - **Nothing secret leaves this module.** Contents, content hashes and values stay in memory for the one operation that needs
//!   them; the wire carries paths, opaque version ids, timestamps, states, names-only compares and content TOKENS (an HMAC with a
//!   per-process random key over the clone, the path and the content hash: equal content in one clone gives one token, nothing can
//!   be learned from it, and it dies with the process). Errors and log lines name files and projects, never content.
//! - **Revisions.** Every detail the service returns or publishes carries `{ boot, seq }`: `boot` is random per process, `seq`
//!   grows (across all vaults) each time a vault's detail changes, clone states and tokens included, so a client keeps the newest.
//! - **Expect.** Push / Reset with `expect` compare each named file's token, inside the vault's queue, with the copy actually about
//!   to be pushed or overwritten: a mismatch is 409 CONTENT_CHANGED and nothing is written. The evaluation an action makes becomes
//!   the vault's current one (published when it changed) before the action may refuse, so a refetch after a 409 shows the new
//!   tokens. Reset also re-reads each copy right before overwriting it (a missing one is created, never replaced): a copy that
//!   changed since the evaluation is left as it is (CONTENT_CHANGED).
//! - **One queue per vault.** Every operation on a vault (a route, a watcher check, a reconcile) runs in that vault's promise chain,
//!   so writes to its clones and to its record never interleave. A failing operation does not break the chain.
//! - **Clones** are the non-archived projects of the vault's workspace whose `repo_key` matches (projects of an archived workspace
//!   count as archived). An archived clone keeps its baselines; a clone that is no longer listed with that repo at all is marked
//!   unlisted and its baselines are pruned only after a grace period (`UNLISTED_CLONE_GRACE_MS`), so one that comes back in time
//!   keeps its `deleted` files flagged rather than copied back in.
//! - **Automatic actions only while the plugin is on and the store is writable:** a `missing` file is copied in (create-only: never
//!   over a file that appeared meanwhile), an `outdated` one updated (re-read right before the write, so an edit made meanwhile is
//!   never overwritten), and a `synced` clone's baseline is stamped. `modified`, `deleted`, `missing-dir` and `refused` files are
//!   never touched. Every clone write also checks the clone root's realpath stays inside the workspaces root.
//! - **Tracked check fails closed:** when git can't answer, the clone keeps its last answer; a path git never answered for is
//!   `refused: unreadable` there (never written) until it does. Such a clone is asked again by its next check once
//!   [`TRACKED_RETRY_MS`] has passed (not only by the next full pass).
//! - **Plugin off:** no watcher, no timer, no write; also checked before each write of a pass already running. Mutations answer 409
//!   `SECRET_FILES_DISABLED`; reads (list, vault, candidates, compare) still answer, evaluated fresh without any automatic action
//!   and without rewriting vaults.json, so Settings can show the vaults that exist.
//! - **Shutdown:** `stop()` returns at once: watchers, timers and git children stop/are killed; `idle()` (awaited last, bounded)
//!   lets an operation already in flight finish.
//! - **Self-writes settle on their own:** a write the service makes fires the clone's watcher; the debounced check re-hashes the
//!   clone, finds it `synced`, and changes nothing: no event, no write.
//! - **Events** (`SECRET_FILES_CHANGED`) go out only when a vault's serialized detail changed.
//! - **No git on the hot path:** `tracked_paths` and `scan_candidates` run on full reconcile passes, operations and reads that need
//!   them, and for a clone git hasn't answered for yet (first seen, or failed: then at most once per [`TRACKED_RETRY_MS`]), never
//!   otherwise on a watcher check.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    CallerPrincipal, SecretFileCandidatesResponse, SecretFileCompareResponse, SecretFileRefusal, SecretFileState, SecretFilesChangedPayload,
    SecretFilesErrorCode, SecretVaultDetail, SecretVaultRevision, SecretVaultsResponse,
};
use orq_secret_files_1::secret_files::files::{self, CloneFileRead, WriteCloneFileOptions, default_git_runner};
use orq_secret_files_1::secret_files::vault_store::{
    SecretVaultStore, SecretVaultStoreError, SecretVaultStoreErrorCode, VaultFileRecord, VaultMutate, VaultRecord,
};
use rt::abort::{AbortController, AbortSignal};
use rt::console::console;
use rt::date::Date;
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::time::{Timer, set_interval, set_timeout};
use rt::{ErrorClass, LocalBoxFuture, Promise, base64, crypto};
use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

// Dependencies

/// One project as the workspace listing has it (the `ProjectSummary` fields the service reads).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretFilesProject {
    pub workspace: String,
    pub name: String,
    /// `ProjectSummary.path`: the clone key in the vault record.
    pub path: String,
    pub repo_key: Option<String>,
    pub is_archived: Option<bool>,
}

/// The vault store's surface the service uses (the real [`SecretVaultStore`], or a test fake). An `Rc<SecretVaultStore>` is one.
#[async_trait(?Send)]
pub trait SecretVaultStoreLike {
    /// See [`SecretVaultStore::writable`].
    fn writable(&self) -> bool;
    /// See [`SecretVaultStore::list`].
    fn list(&self) -> Vec<VaultRecord>;
    /// See [`SecretVaultStore::get`].
    fn get(&self, workspace: &str, repo_key: &str) -> Option<VaultRecord>;
    /// See [`SecretVaultStore::update`]: queued now.
    fn update(self: Rc<Self>, workspace: &str, repo_key: &str, mutate: VaultMutate) -> Promise<rt::Result<Option<VaultRecord>>>;
    /// See [`SecretVaultStore::read_content`].
    async fn read_content(&self, sha256: &str) -> rt::Result<Vec<u8>>;
}
#[async_trait(?Send)]
impl SecretVaultStoreLike for SecretVaultStore {
    fn writable(&self) -> bool {
        SecretVaultStore::writable(self)
    }
    fn list(&self) -> Vec<VaultRecord> {
        SecretVaultStore::list(self)
    }
    fn get(&self, workspace: &str, repo_key: &str) -> Option<VaultRecord> {
        SecretVaultStore::get(self, workspace, repo_key)
    }
    fn update(self: Rc<Self>, workspace: &str, repo_key: &str, mutate: VaultMutate) -> Promise<rt::Result<Option<VaultRecord>>> {
        SecretVaultStore::update(&self, workspace, repo_key, mutate)
    }
    async fn read_content(&self, sha256: &str) -> rt::Result<Vec<u8>> {
        SecretVaultStore::read_content(self, sha256).await
    }
}

/// Clone I/O, supplied by host helpers or the box-aware transport. A method left out is the host helper of `files`.
#[async_trait(?Send)]
pub trait SecretFilesFileOps {
    async fn read_clone_file(&self, clone_root: &str, rel_path: &str) -> rt::Result<CloneFileRead> {
        files::read_clone_file(clone_root, rel_path).await
    }
    async fn write_clone_file(&self, clone_root: &str, rel_path: &str, content: &[u8], mode: Option<u32>, options: WriteCloneFileOptions) -> rt::Result<()> {
        files::write_clone_file(clone_root, rel_path, content, mode, options).await
    }
    /// `signal` aborts the git run (shutdown).
    async fn scan_candidates(&self, clone_root: &str, signal: Option<AbortSignal>) -> rt::Result<Vec<String>> {
        Ok(files::scan_candidates(clone_root, Some(default_git_runner()), signal).await)
    }
    /// Fails when git fails or `signal` aborts: never "nothing tracked" on a guess.
    async fn tracked_paths(&self, clone_root: &str, rel_paths: &[String], signal: Option<AbortSignal>) -> rt::Result<IndexSet<String>> {
        files::tracked_paths(clone_root, rel_paths, Some(default_git_runner()), signal).await
    }
}

/// `DEFAULT_FILE_OPS`: the host helpers.
struct DefaultFileOps;
impl SecretFilesFileOps for DefaultFileOps {}

/// An open directory watch.
pub trait SecretFilesWatchHandle {
    /// Idempotent.
    fn close(&self);
}

/// A watch's `onChange`: the entry name the event is about (`None` when the platform doesn't say).
pub type SecretFilesWatchChange = Rc<dyn Fn(Option<&str>)>;
/// A watch's `onError`.
pub type SecretFilesWatchFailure = Rc<dyn Fn(&rt::Error)>;
/// Watch one existing directory, non-recursively: `(dir, on_change, on_error)`. May fail at once (ENOENT, ENOSPC).
pub type SecretFilesWatchFn = Rc<dyn Fn(&str, SecretFilesWatchChange, SecretFilesWatchFailure) -> rt::Result<Rc<dyn SecretFilesWatchHandle>>>;

/// The host's [`SecretFilesWatchFn`]: `fs.watch`. `Rc::new(default_watch)` where the type is wanted.
pub fn default_watch(dir: &str, on_change: SecretFilesWatchChange, on_error: SecretFilesWatchFailure) -> rt::Result<Rc<dyn SecretFilesWatchHandle>> {
    todo!()
}

/// A watched directory's identity (device + inode), or `None` when it isn't a directory now.
pub type SecretFilesDirIdentityFn = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Option<String>>>;

/// The host's [`SecretFilesDirIdentityFn`]: `<dev>:<ino>` of a `stat`; any failure is `None`.
pub async fn default_dir_identity(dir: &str) -> Option<String> {
    todo!()
}

/// What [`SecretFilesTimers`] hands out; only the timers that made it read it.
pub type SecretFilesTimerHandle = Rc<dyn Any>;

/// Timers (injectable: tests fire them by hand). The defaults never keep the daemon alive.
pub trait SecretFilesTimers {
    fn set_timeout(&self, f: Rc<dyn Fn()>, ms: i64) -> SecretFilesTimerHandle;
    fn clear_timeout(&self, handle: &SecretFilesTimerHandle);
    fn set_interval(&self, f: Rc<dyn Fn()>, ms: i64) -> SecretFilesTimerHandle;
    fn clear_interval(&self, handle: &SecretFilesTimerHandle);
}

/// TS's private `realTimers`: `rt::time`.
struct RealTimers;
impl RealTimers {
    fn clear(handle: &SecretFilesTimerHandle) {
        if let Some(timer) = handle.downcast_ref::<Timer>() {
            timer.clear();
        }
    }
}
impl SecretFilesTimers for RealTimers {
    fn set_timeout(&self, f: Rc<dyn Fn()>, ms: i64) -> SecretFilesTimerHandle {
        Rc::new(set_timeout(ms, move || f()).unref())
    }
    fn clear_timeout(&self, handle: &SecretFilesTimerHandle) {
        Self::clear(handle);
    }
    fn set_interval(&self, f: Rc<dyn Fn()>, ms: i64) -> SecretFilesTimerHandle {
        Rc::new(set_interval(ms, move || f()).unref())
    }
    fn clear_interval(&self, handle: &SecretFilesTimerHandle) {
        Self::clear(handle);
    }
}

/// The service's logger: `warn` and `error` are used.
pub use rt::console::Logger as SecretFilesLogger;

/// The constructor argument of [`SecretFilesService`]: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct SecretFilesServiceOptions {
    pub store: Rc<dyn SecretVaultStoreLike>,
    /// Every workspace's projects, archived ones flagged (a project of an archived workspace counts as archived).
    pub list_projects: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Vec<SecretFilesProject>>>>,
    /// Whether the "Secret files" plugin is on now.
    pub plugin_enabled: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<bool>>>,
    /// Subscribe to plugin state changes (called with the plugin's `enabled`); `off()` unsubscribes.
    pub on_plugin_change: Rc<dyn Fn(Rc<dyn Fn(bool)>) -> Subscription>,
    /// Where `SECRET_FILES_CHANGED` payloads go (the broadcaster). An error is only logged.
    pub publish: Rc<dyn Fn(SecretFilesChangedPayload) -> rt::Result<()>>,
    /// The host helpers when `None`.
    pub files: Option<Rc<dyn SecretFilesFileOps>>,
    /// [`default_watch`] when `None`.
    pub watch: Option<SecretFilesWatchFn>,
    /// [`default_dir_identity`] when `None`.
    pub dir_identity: Option<SecretFilesDirIdentityFn>,
    /// The workspaces root, read per write (it can move): a clone root whose realpath is not inside it is never written to.
    /// `None`: no such check (tests).
    pub workspaces_root: Option<Rc<dyn Fn() -> String>>,
    /// How long an unlisted clone keeps its baselines before they are pruned (default 7 days).
    pub unlisted_grace_ms: Option<i64>,
    /// `rt::time` when `None`.
    pub timers: Option<Rc<dyn SecretFilesTimers>>,
    /// `new Date()` when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `rt::fs::realpath` when `None`.
    pub realpath: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<String>>>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn SecretFilesLogger>>,
    /// Per-clone watcher debounce (spec §5: 500 ms).
    pub debounce_ms: Option<i64>,
    /// Debounce of the reconcile a projects listing asks for (default 1000).
    pub list_debounce_ms: Option<i64>,
    /// The safety-net reconcile interval (spec §5: 5 minutes).
    pub interval_ms: Option<i64>,
}
impl SecretFilesServiceOptions {
    /// The required ones; every other field is `None`.
    pub fn new(
        store: Rc<dyn SecretVaultStoreLike>,
        list_projects: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Vec<SecretFilesProject>>>>,
        plugin_enabled: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<bool>>>,
        on_plugin_change: Rc<dyn Fn(Rc<dyn Fn(bool)>) -> Subscription>,
        publish: Rc<dyn Fn(SecretFilesChangedPayload) -> rt::Result<()>>,
    ) -> Self {
        Self {
            store,
            list_projects,
            plugin_enabled,
            on_plugin_change,
            publish,
            files: None,
            watch: None,
            dir_identity: None,
            workspaces_root: None,
            unlisted_grace_ms: None,
            timers: None,
            now: None,
            realpath: None,
            logger: None,
            debounce_ms: None,
            list_debounce_ms: None,
            interval_ms: None,
        }
    }
}

// Errors and callers

/// TS's private `STATUS`.
const fn status_of(code: SecretFilesErrorCode) -> i64 {
    match code {
        SecretFilesErrorCode::SecretFilesDisabled => 409,
        SecretFilesErrorCode::InvalidRequest => 400,
        SecretFilesErrorCode::InvalidPath => 400,
        SecretFilesErrorCode::InvalidClone => 400,
        SecretFilesErrorCode::VaultNotFound => 404,
        SecretFilesErrorCode::FileNotManaged => 400,
        SecretFilesErrorCode::FileRefused => 409,
        SecretFilesErrorCode::SourceMissing => 409,
        SecretFilesErrorCode::NotEnvFormat => 400,
        SecretFilesErrorCode::TooManyFiles => 400,
        SecretFilesErrorCode::NothingToPush => 409,
        SecretFilesErrorCode::ContentChanged => 409,
        SecretFilesErrorCode::SecretFilesUnavailable => 503,
        SecretFilesErrorCode::SecretFilesError => 500,
    }
}

/// A refusal with its contract status. The message names files and projects, never content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretFilesError {
    /// The code's HTTP status.
    pub status: i64,
    pub code: SecretFilesErrorCode,
    pub message: String,
}
impl SecretFilesError {
    pub fn new(code: SecretFilesErrorCode, message: impl Into<String>) -> Self {
        Self { status: status_of(code), code, message: message.into() }
    }
}
impl ErrorClass for SecretFilesError {
    fn name(&self) -> Cow<'static, str> {
        "SecretFilesError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".into(), self.status.into())])
    }
}

/// Any thrown value as a [`SecretFilesError`]. A store error keeps its code with a fixed message; anything else is a 500 with a
/// fixed message (its own message may say anything, so it is not sent).
pub fn to_secret_files_error(error: &rt::Error) -> SecretFilesError {
    if let Some(own) = error.downcast_ref::<SecretFilesError>() {
        return own.clone();
    }
    match error.downcast_ref::<SecretVaultStoreError>().map(|store| store.code) {
        Some(SecretVaultStoreErrorCode::SecretFilesUnavailable) => {
            SecretFilesError::new(SecretFilesErrorCode::SecretFilesUnavailable, "The secret files vault could not be read; changes are refused.")
        }
        Some(SecretVaultStoreErrorCode::SecretFilesError) => SecretFilesError::new(SecretFilesErrorCode::SecretFilesError, "The secret files vault failed."),
        None => SecretFilesError::new(SecretFilesErrorCode::SecretFilesError, "The secret files operation failed."),
    }
}

/// Who a version is stamped with. TS's default argument is the user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SecretFilesActor {
    #[default]
    User,
    Agent { thread_id: String },
}

/// The request's principal as an actor: an in-chat agent is itself; everyone else acts as the user.
pub fn actor_of(principal: Option<&CallerPrincipal>) -> SecretFilesActor {
    match principal {
        Some(CallerPrincipal::Agent(agent)) => SecretFilesActor::Agent { thread_id: agent.thread_id.clone() },
        _ => SecretFilesActor::User,
    }
}

// States (spec §4)

/// One managed file in one clone, as last evaluated. `sha256`/`mode` are host-only.
#[derive(Clone, Debug)]
struct FileEval {
    path: String,
    state: SecretFileState,
    refusal: Option<SecretFileRefusal>,
    sha256: Option<String>,
    mode: Option<u32>,
}

/// The content's sha256, hex.
pub fn sha256_of(content: &[u8]) -> String {
    crypto::sha256_hex(content)
}

/// What [`clone_file_state`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloneFileState {
    pub state: SecretFileState,
    /// Set with `SecretFileState::Refused`.
    pub refusal: Option<SecretFileRefusal>,
}

/// The §4 state of one clone file: `read` is the clone's copy (already known not to be tracked), `baseline_id` the vault version that
/// clone last had, `hash` the copy's sha256 when it is known already. A missing file whose directory is gone is `missing-dir`
/// whether or not it had a baseline (nothing can be restored there).
pub fn clone_file_state(file: &VaultFileRecord, read: &CloneFileRead, baseline_id: Option<&str>, hash: Option<&str>) -> CloneFileState {
    todo!()
}

// Runtime state per vault

struct DirWatch {
    handle: RefCell<Option<Rc<dyn SecretFilesWatchHandle>>>,
    /// The watched directory's identity when it was armed: a different one now means it was replaced.
    identity: RefCell<Option<String>>,
    /// Entry names in this dir that matter (managed names; at the root also every path's first segment).
    names: RefCell<IndexSet<String>>,
}

/// What git last said about a clone's managed paths: `tracked` among `checked`. A path not in `checked` (git failed before it was
/// ever asked about it) is unknown, and an unknown path is refused `unreadable`, never written, until git answers. A failing git
/// keeps the last answer. The default: nothing known.
#[derive(Clone, Debug, Default)]
struct TrackedState {
    tracked: IndexSet<String>,
    checked: IndexSet<String>,
}

#[derive(Default)]
struct CloneWatch {
    /// By directory relative to the clone root ("": the root).
    dirs: RefCell<IndexMap<String, Rc<DirWatch>>>,
    /// The pending debounced check.
    timer: RefCell<Option<SecretFilesTimerHandle>>,
}

/// By clone path, then managed path.
type CloneEvals = IndexMap<String, IndexMap<String, FileEval>>;

struct VaultRuntime {
    workspace: String,
    repo_key: String,
    /// The tail of the vault's chain.
    queue: RefCell<Promise<()>>,
    /// The vault's clones as last listed.
    clones: RefCell<Vec<SecretFilesProject>>,
    /// `None`: not evaluated (or stale: plugin off).
    evals: RefCell<Option<CloneEvals>>,
    /// Per clone: the managed paths git tracks there (refreshed on full passes).
    tracked: RefCell<IndexMap<String, TrackedState>>,
    /// Per clone: when git last failed to tell what is tracked there (ms; cleared when it answers).
    tracked_failed_at: RefCell<IndexMap<String, i64>>,
    /// Per clone: its conventional candidates (refreshed on full passes and scans).
    candidates: RefCell<IndexMap<String, Vec<String>>>,
    /// The last detail published (serialized, without its revision), `None` before any.
    last_published: RefCell<Option<String>>,
    /// The revision of that detail.
    revision: RefCell<Option<SecretVaultRevision>>,
    watches: RefCell<IndexMap<String, Rc<CloneWatch>>>,
    /// Operations queued or running; at 0 a runtime whose vault doesn't exist is forgotten.
    pending: Cell<usize>,
}

/// An unlisted clone (no longer a project of the vault's repo in its workspace: moved, renamed, removed, or a listing that briefly
/// missed it) keeps its baselines this long before they are pruned. Within it, a clone that comes back still has them: a file it had
/// deleted stays `deleted` (flagged) instead of reading as `missing` and being copied back in. After it, a clone at that path counts
/// as new. Clone files are never touched by pruning either way.
const UNLISTED_CLONE_GRACE_MS: i64 = 7 * 24 * 60 * 60_000;

/// A clone where git hasn't answered for every managed path (it failed): a light check (a watcher's, a listing's) asks git again
/// once this long has passed since its last failure, instead of leaving those paths refused until the next full pass.
pub const TRACKED_RETRY_MS: i64 = 30_000;

// The service

/// The sync engine. Everything a caller awaits keeps running when the caller goes away: operations live on their vault's queue.
pub struct SecretFilesService {
    options: SecretFilesServiceOptions,
    files: Rc<dyn SecretFilesFileOps>,
    watch_fn: SecretFilesWatchFn,
    dir_identity: SecretFilesDirIdentityFn,
    timers: Rc<dyn SecretFilesTimers>,
    now: Rc<dyn Fn() -> Date>,
    realpath: Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<String>>>,
    logger: Rc<dyn SecretFilesLogger>,
    debounce_ms: i64,
    list_debounce_ms: i64,
    interval_ms: i64,
    unlisted_grace_ms: i64,

    /// This process's revision `boot`; `seq` counts every detail published, across vaults.
    boot: String,
    seq: Cell<i64>,
    /// The per-process key of the clone files' content tokens (never leaves memory).
    token_key: Vec<u8>,
    /// Aborted by `stop()`: kills git runs in flight.
    abort: AbortController,

    /// By workspace and repo key.
    runtimes: RefCell<IndexMap<String, Rc<VaultRuntime>>>,
    /// The operations `idle()` waits for, by a running number.
    inflight: RefCell<IndexMap<u64, Promise<()>>>,
    next_inflight: Cell<u64>,
    enabled: Cell<bool>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    unsubscribe: RefCell<Option<Subscription>>,
    interval: RefCell<Option<SecretFilesTimerHandle>>,
    list_timer: RefCell<Option<SecretFilesTimerHandle>>,
    reconciling: RefCell<Option<Promise<()>>>,
    reconcile_again: Cell<bool>,
    reconcile_full: Cell<bool>,
}

impl SecretFilesService {
    /// Idle until [`Self::start`]. The defaults of the options are applied here.
    pub fn new(options: SecretFilesServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            files: options.files.clone().unwrap_or_else(|| Rc::new(DefaultFileOps)),
            watch_fn: options.watch.clone().unwrap_or_else(|| Rc::new(default_watch)),
            dir_identity: options.dir_identity.clone().unwrap_or_else(|| Rc::new(|dir| Box::pin(async move { default_dir_identity(&dir).await }))),
            timers: options.timers.clone().unwrap_or_else(|| Rc::new(RealTimers)),
            now: options.now.clone().unwrap_or_else(|| Rc::new(Date::now)),
            realpath: options.realpath.clone().unwrap_or_else(|| Rc::new(|path| Box::pin(async move { rt::fs::realpath(&path).await }))),
            logger: options.logger.clone().unwrap_or_else(console),
            debounce_ms: options.debounce_ms.unwrap_or(500),
            list_debounce_ms: options.list_debounce_ms.unwrap_or(1000),
            interval_ms: options.interval_ms.unwrap_or(5 * 60_000),
            unlisted_grace_ms: options.unlisted_grace_ms.unwrap_or(UNLISTED_CLONE_GRACE_MS),
            boot: base64::encode_url(crypto::random_bytes(12)),
            seq: Cell::new(0),
            token_key: crypto::random_bytes(32),
            abort: AbortController::new(),
            runtimes: RefCell::default(),
            inflight: RefCell::default(),
            next_inflight: Cell::new(0),
            enabled: Cell::new(false),
            started: Cell::new(false),
            stopped: Cell::new(false),
            unsubscribe: RefCell::default(),
            interval: RefCell::default(),
            list_timer: RefCell::default(),
            reconciling: RefCell::default(),
            reconcile_again: Cell::new(false),
            reconcile_full: Cell::new(false),
            options,
        })
    }

    // -- lifecycle

    /// Subscribe to the plugin and, when it is on, arm the interval and run the first reconcile (in the background). A plugin state
    /// that can't be read counts as off.
    pub async fn start(self: &Rc<Self>) {
        todo!()
    }

    /// Stop at once, without waiting: the plugin subscription, every watcher and timer, and git runs in flight (killed). Nothing
    /// starts or writes to a clone afterwards; an operation already past its last check may still be finishing its vault write:
    /// `idle()` resolves once it has (shutdown awaits it last, bounded).
    pub fn stop(&self) {
        todo!()
    }

    /// Resolves once no operation, reconcile or check is in flight (tests; shutdown).
    pub async fn idle(&self) {
        todo!()
    }

    /// Whether the plugin is on, as last heard.
    pub fn is_enabled(&self) -> bool {
        self.enabled.get()
    }

    // -- reconcile triggers

    /// A workspace's projects were listed: a (debounced) light reconcile, so new clones get their files.
    pub fn notify_projects_listed(self: &Rc<Self>) {
        todo!()
    }

    /// A project was just created or cloned at `path`: its vault (if its repo has one in its workspace) is reconciled now, so the
    /// clone has its files when the create route answers. Never fails.
    pub async fn notify_project_created(self: &Rc<Self>, path: &str) {
        todo!()
    }

    /// One reconcile pass over every vault: re-list projects, recompute, apply the automatic actions, prune unlisted clones, re-arm
    /// watchers, publish what changed. `full` (TS's default) re-runs the candidate scan and the tracked check in every clone; a
    /// light pass runs git only for clones it hasn't seen. Concurrent calls coalesce into one more pass. Runs from now, awaited or not.
    pub fn reconcile(self: &Rc<Self>, full: bool) -> Promise<()> {
        todo!()
    }

    // -- reads. Their arguments are what a caller sent, checked here: `Null` is TS's `undefined`.

    /// Every vault's summary.
    pub async fn list(self: &Rc<Self>) -> rt::Result<SecretVaultsResponse> {
        todo!()
    }

    /// One vault's detail (404 VAULT_NOT_FOUND). `get_vault("acme", "github.com/acme/engine")`, or the raw JSON values.
    pub async fn get_vault(self: &Rc<Self>, workspace: impl Into<Value>, repo_key: impl Into<Value>) -> rt::Result<SecretVaultDetail> {
        todo!()
    }

    /// The names-only compare of a clone's copy (left) against the vault's (right). `query`: an object with `workspace`, `repoKey`,
    /// `projectPath` and `path`.
    pub async fn compare(self: &Rc<Self>, query: &Value) -> rt::Result<SecretFileCompareResponse> {
        todo!()
    }

    /// The setup scan: every conventional candidate in every clone (plus the vault's managed files), or just `path` (one hand-typed
    /// path), with the clones' distinct copies as variants. `query`: an object with `workspace`, `repoKey` and perhaps `path`.
    pub async fn candidates(self: &Rc<Self>, query: &Value) -> rt::Result<SecretFileCandidatesResponse> {
        todo!()
    }

    // -- mutations. `request` is the raw body: a malformed one is a `SecretFilesError`.

    /// Create the vault (or add files to it): each file's first version from its source. `request`: a `SetupSecretVaultRequest`.
    pub async fn setup(self: &Rc<Self>, request: &Value, actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        todo!()
    }

    /// Add, exclude, include or stop managing files (`request`: an `UpdateSecretFilesRequest`). A file that stops being managed
    /// (unmanage, or an exclude of a managed file) is RETIRED: it stops syncing, clones keep their copies, and the vault keeps its
    /// version history (`VaultRecord::retired`, for manual recovery). Adding the path again starts a new history from its source;
    /// the retired one is kept (a later retirement of the same path merges both, newest first, capped at the history limit).
    pub async fn update_files(self: &Rc<Self>, request: &Value, actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        todo!()
    }

    /// Push (clone → vault): each selected `modified` file becomes the vault's new version and that clone's baseline; every
    /// `synced`/`outdated` clone is then updated, other `modified` ones stay flagged against the new version. `deleted` files are
    /// never pushed. `request`: a `SecretFilesCloneRequest`.
    pub async fn push(self: &Rc<Self>, request: &Value, actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        todo!()
    }

    /// Reset (vault → clone): overwrite the clone's `modified`/`deleted`/`outdated`/`missing` files. `request`: a
    /// `SecretFilesCloneRequest`.
    pub async fn reset(self: &Rc<Self>, request: &Value, _actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        todo!()
    }

    /// Delete the vault. Clone files are left as they are.
    pub async fn delete_vault(self: &Rc<Self>, workspace: impl Into<Value>, repo_key: impl Into<Value>) -> rt::Result<()> {
        todo!()
    }
}
