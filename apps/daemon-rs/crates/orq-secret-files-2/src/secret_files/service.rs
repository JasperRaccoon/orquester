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
    CallerPrincipal, SECRET_FILE_HISTORY_MAX, SECRET_FILES_MAX_PER_VAULT, SecretFileCandidate, SecretFileCandidateClone, SecretFileCandidateFormat,
    SecretFileCandidateKey, SecretFileCandidateRefusal, SecretFileCandidatesResponse, SecretFileCloneState, SecretFileCompareResponse,
    SecretFileRefusal, SecretFileSource, SecretFileState, SecretFileToManage, SecretFileUpdatedBy, SecretFileUpdatedByKind, SecretFileVariant,
    SecretFilesChangedPayload, SecretFilesClone, SecretFilesErrorCode, SecretVaultDetail, SecretVaultFile, SecretVaultRevision, SecretVaultsResponse,
    is_conventional_secret_file_name, is_in_secret_file_tool_folder, repo_key_problem, secret_file_needs_attention, secret_file_path_problem,
};
use orq_config_3::config_pkg::{SecretVaultUpdatedByKind, is_valid_name};
use orq_secret_files_1::secret_files::files::{
    self, CloneFileError, CloneFileRead, CloneFileRefusal, WriteCloneFileOptions, compare_contents, default_git_runner, merge_env_contents, parse_env,
};
use orq_secret_files_1::secret_files::vault_store::{
    SecretVaultStore, SecretVaultStoreError, SecretVaultStoreErrorCode, VaultFileRecord, VaultMutate, VaultRecord,
};
use rt::abort::{AbortController, AbortSignal};
use rt::console::console;
use rt::date::Date;
use rt::events::Subscription;
use rt::fs::{self, WatchOptions};
use rt::json::{self, Map, Value};
use rt::promise::{all_settled, tick};
use rt::time::{Timer, set_interval, set_timeout};
use rt::{Deferred, ErrorClass, LocalBoxFuture, Promise, base64, crypto, date, intl, path, sort, spawn, str16};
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
    let watcher = fs::watch(dir, WatchOptions::default(), move |event| on_change(Some(&event.filename)))?;
    watcher.on_error(move |error| on_error(error));
    Ok(Rc::new(HostWatch(watcher)))
}

/// A [`default_watch`].
struct HostWatch(fs::FsWatcher);
impl SecretFilesWatchHandle for HostWatch {
    fn close(&self) {
        self.0.close();
    }
}

/// A watched directory's identity (device + inode), or `None` when it isn't a directory now.
pub type SecretFilesDirIdentityFn = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Option<String>>>;

/// The host's [`SecretFilesDirIdentityFn`]: `<dev>:<ino>` of a `stat`; any failure is `None`.
pub async fn default_dir_identity(dir: &str) -> Option<String> {
    let stats = fs::stat(dir).await.ok()?;
    stats.is_directory().then(|| format!("{}:{}", stats.dev, stats.ino))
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

fn updated_by_of(actor: &SecretFilesActor, project_name: &str) -> SecretFileUpdatedBy {
    let project_name = Some(project_name.to_string());
    match actor {
        SecretFilesActor::Agent { thread_id } => SecretFileUpdatedBy { kind: SecretFileUpdatedByKind::Agent, thread_id: Some(thread_id.clone()), project_name },
        SecretFilesActor::User => SecretFileUpdatedBy { kind: SecretFileUpdatedByKind::User, thread_id: None, project_name },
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
impl FileEval {
    /// A path refused without a look at the clone's copy.
    fn refused(path: &str, refusal: SecretFileRefusal) -> Self {
        Self { path: path.into(), state: SecretFileState::Refused, refusal: Some(refusal), sha256: None, mode: None }
    }
    /// `read` (whose content's hash is `sha256`) against the vault and the clone's baseline.
    fn of(file: &VaultFileRecord, read: &CloneFileRead, baseline_id: Option<&str>, sha256: Option<String>) -> Self {
        let CloneFileState { state, refusal } = clone_file_state(file, read, baseline_id, sha256.as_deref());
        let mode = match read {
            CloneFileRead::File { mode, .. } => Some(*mode),
            _ => None,
        };
        Self { path: file.path.clone(), state, refusal, sha256, mode }
    }
}

/// The hash of the copy read, when there is one.
fn sha_of_read(read: &CloneFileRead) -> Option<String> {
    match read {
        CloneFileRead::File { content, .. } => Some(sha256_of(content)),
        _ => None,
    }
}

/// What a read that failed counts as.
const UNREADABLE: CloneFileRead = CloneFileRead::Refused { refusal: CloneFileRefusal::Unreadable };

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
    let of = |state| CloneFileState { state, refusal: None };
    let content = match read {
        CloneFileRead::Refused { refusal } => return CloneFileState { state: SecretFileState::Refused, refusal: Some((*refusal).into()) },
        CloneFileRead::Missing { parent_exists: false } => return of(SecretFileState::MissingDir),
        CloneFileRead::Missing { parent_exists: true } => {
            return of(if baseline_id.is_none() { SecretFileState::Missing } else { SecretFileState::Deleted });
        }
        CloneFileRead::File { content, .. } => content,
    };
    let current = file.versions.first();
    let sha = hash.map_or_else(|| sha256_of(content), str::to_string);
    if current.is_some_and(|current| current.sha256 == sha) {
        return of(SecretFileState::Synced);
    }
    // A baseline evicted from the history is unknown: the copy can't be proven untouched.
    let baseline = baseline_id.and_then(|id| file.versions.iter().find(|version| version.id == id));
    if let (Some(baseline), Some(current)) = (baseline, current)
        && baseline.id != current.id
        && baseline.sha256 == sha
    {
        return of(SecretFileState::Outdated);
    }
    of(SecretFileState::Modified)
}

// Validation. A value is what a caller sent, `None` TS's `undefined`.

const LIST_MAX: usize = 200;

fn invalid(message: impl Into<String>) -> rt::Error {
    refusal(SecretFilesErrorCode::InvalidRequest, message)
}

/// `new SecretFilesError(code, message)`, as thrown.
fn refusal(code: SecretFilesErrorCode, message: impl Into<String>) -> rt::Error {
    SecretFilesError::new(code, message).into()
}

fn vault_not_found() -> rt::Error {
    refusal(SecretFilesErrorCode::VaultNotFound, "This repo has no secret files vault in this workspace.")
}

fn not_managed(path: &str) -> rt::Error {
    refusal(SecretFilesErrorCode::FileNotManaged, format!("{path} is not one of this vault's files."))
}

fn text_of(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// The workspace and the repo key.
fn vault_id_of(workspace: Option<&Value>, repo_key: Option<&Value>) -> rt::Result<(String, String)> {
    let Some(workspace) = text_of(workspace).filter(|name| is_valid_name(name)) else {
        return Err(invalid("Invalid workspace name."));
    };
    let repo_key = text_of(repo_key).unwrap_or_default();
    if let Some(problem) = repo_key_problem(repo_key) {
        return Err(invalid(problem));
    }
    Ok((workspace.into(), repo_key.into()))
}

fn path_of(path: Option<&Value>) -> rt::Result<String> {
    path_of_text(text_of(path).unwrap_or_default())
}
fn path_of_text(path: &str) -> rt::Result<String> {
    match secret_file_path_problem(path) {
        Some(problem) => Err(refusal(SecretFilesErrorCode::InvalidPath, problem)),
        None => Ok(path.into()),
    }
}

/// A path being ADDED (setup, add, a hand-typed scan): also never inside an agent-tool folder. Removing such a path still works
/// ([`path_of`]).
fn new_path_of(path: Option<&Value>) -> rt::Result<String> {
    let valid = path_of(path)?;
    if is_in_secret_file_tool_folder(&valid) {
        return Err(refusal(
            SecretFilesErrorCode::InvalidPath,
            "Files inside agent tool folders (like .claude/worktrees) or node_modules can't be synced.",
        ));
    }
    Ok(valid)
}

fn path_list_of(value: Option<&Value>, field: &str) -> rt::Result<Option<IndexSet<String>>> {
    let Some(value) = value else { return Ok(None) };
    let Some(list) = value.as_array().filter(|list| list.len() <= LIST_MAX) else {
        return Err(invalid(format!("{field} must be a list of at most {LIST_MAX} paths.")));
    };
    list.iter().map(|path| path_of(Some(path))).collect::<rt::Result<_>>().map(Some)
}

fn source_of(value: Option<&Value>) -> rt::Result<SecretFileSource> {
    let Some(record) = value.and_then(Value::as_object) else { return Err(invalid("Each file needs a source.")) };
    if record.get("merge") == Some(&Value::Bool(true)) {
        return match text_of(record.get("primary")) {
            None | Some("") => Err(invalid("A merged source needs a primary project.")),
            Some(primary) => Ok(SecretFileSource::Merge { merge: true, primary: primary.into() }),
        };
    }
    match text_of(record.get("projectPath")) {
        None | Some("") => Err(invalid("A source needs a project.")),
        Some(project_path) => Ok(SecretFileSource::Clone { project_path: project_path.into() }),
    }
}

fn file_sources_of(value: Option<&Value>, field: &str) -> rt::Result<Vec<SecretFileToManage>> {
    let Some(list) = value.and_then(Value::as_array).filter(|list| list.len() <= LIST_MAX) else {
        return Err(invalid(format!("{field} must be a list of at most {LIST_MAX} files.")));
    };
    let mut seen = IndexSet::new();
    let mut out = Vec::new();
    for entry in list {
        let Some(record) = entry.as_object() else { return Err(invalid(format!("Each entry of {field} needs a path and a source."))) };
        let path = new_path_of(record.get("path"))?;
        if !seen.insert(path.clone()) {
            return Err(invalid(format!("{path} is listed twice.")));
        }
        out.push(SecretFileToManage { path, source: source_of(record.get("source"))? });
    }
    Ok(out)
}

fn disjoint<'a>(lists: impl IntoIterator<Item = Vec<&'a String>>) -> rt::Result<()> {
    let mut seen = IndexSet::new();
    for path in lists.into_iter().flatten() {
        if !seen.insert(path) {
            return Err(invalid(format!("{path} is listed under more than one change.")));
        }
    }
    Ok(())
}

/// `SecretFilesCloneRequest.expect`: path → the content token the caller saw (`None`: no copy).
fn expect_of(value: Option<&Value>) -> rt::Result<Option<IndexMap<String, Option<String>>>> {
    let Some(value) = value else { return Ok(None) };
    let Some(entries) = value.as_object() else { return Err(invalid("expect must map file paths to content tokens.")) };
    if entries.len() > LIST_MAX {
        return Err(invalid(format!("expect may name at most {LIST_MAX} files.")));
    }
    let mut out = IndexMap::new();
    for (path, token) in entries {
        let token = match token {
            Value::Null => None,
            Value::String(token) if !token.is_empty() && str16::len(token) <= 200 => Some(token.clone()),
            _ => return Err(invalid("Each expected content token must be a token or null.")),
        };
        out.insert(path_of_text(path)?, token);
    }
    Ok(Some(out))
}

const fn refusal_text(refusal: SecretFileRefusal) -> &'static str {
    match refusal {
        SecretFileRefusal::Tracked => "is tracked by git",
        SecretFileRefusal::Symlink => "is a symlink or sits under one",
        SecretFileRefusal::Outside => "resolves outside the project",
        SecretFileRefusal::NotAFile => "is not a regular file",
        SecretFileRefusal::TooLarge => "is too large",
        SecretFileRefusal::Unreadable => "can't be read",
    }
}

// Runtime state per vault

struct DirWatch {
    handle: RefCell<Option<Rc<dyn SecretFilesWatchHandle>>>,
    /// The watched directory's identity when it was armed: a different one now means it was replaced.
    identity: RefCell<Option<String>>,
    /// Entry names in this dir that matter (managed names; at the root also every path's first segment).
    names: RefCell<IndexSet<String>>,
}
impl DirWatch {
    /// Close the handle, if there is one, and forget it.
    fn close(&self) {
        let handle = self.handle.borrow_mut().take();
        if let Some(handle) = handle {
            handle.close();
        }
    }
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
    tracked_failed_at: RefCell<IndexMap<String, f64>>,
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

#[derive(Default)]
struct RefreshOptions {
    /// A fresh listing (sets the clones, allows pruning); absent: the last one.
    projects: Option<Rc<Vec<SecretFilesProject>>>,
    /// Only this clone (a watcher check).
    only: Option<String>,
    /// Re-run the candidate scan for every clone (else only for clones without one).
    scan: bool,
    /// Likewise the tracked check.
    git: bool,
    /// Apply §4's automatic actions (only while enabled and writable).
    auto: bool,
}

/// The baselines to stamp in one clone: `(path, version id)`.
struct BaselineChange {
    clone_path: String,
    entries: Vec<(String, String)>,
}

const RESETTABLE: &[SecretFileState] = &[SecretFileState::Modified, SecretFileState::Deleted, SecretFileState::Outdated, SecretFileState::Missing];

/// An unlisted clone (no longer a project of the vault's repo in its workspace: moved, renamed, removed, or a listing that briefly
/// missed it) keeps its baselines this long before they are pruned. Within it, a clone that comes back still has them: a file it had
/// deleted stays `deleted` (flagged) instead of reading as `missing` and being copied back in. After it, a clone at that path counts
/// as new. Clone files are never touched by pruning either way.
const UNLISTED_CLONE_GRACE_MS: i64 = 7 * 24 * 60 * 60_000;

/// A clone where git hasn't answered for every managed path (it failed): a light check (a watcher's, a listing's) asks git again
/// once this long has passed since its last failure, instead of leaving those paths refused until the next full pass.
pub const TRACKED_RETRY_MS: i64 = 30_000;

fn vault_key_of(workspace: &str, repo_key: &str) -> String {
    format!("{workspace}\0{repo_key}")
}

/// What a log line may say of an error: its code, else its class.
fn error_text(error: &rt::Error) -> &str {
    error.code().unwrap_or_else(|| error.name())
}

/// A create-only write that found a file already there.
fn already_there(error: &rt::Error) -> bool {
    error.downcast_ref::<CloneFileError>().is_some_and(|error| error.exists)
}

/// An added file's first content and the clone it came from.
struct SourceContent {
    path: String,
    content: Vec<u8>,
    clone: SecretFilesProject,
}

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
        if self.started.get() || self.stopped.get() {
            return;
        }
        self.started.set(true);
        let service = Rc::downgrade(self);
        let subscription = (self.options.on_plugin_change)(Rc::new(move |enabled| {
            if let Some(service) = service.upgrade() {
                service.plugin_changed(enabled);
            }
        }));
        *self.unsubscribe.borrow_mut() = Some(subscription);
        let enabled = match (self.options.plugin_enabled)().await {
            Ok(enabled) => enabled,
            Err(error) => {
                self.logger.warn(&format!("secret-files: could not read the plugin state ({}); treating it as off", error_text(&error)));
                false
            }
        };
        if !self.stopped.get() {
            self.plugin_changed(enabled);
        }
    }

    /// Stop at once, without waiting: the plugin subscription, every watcher and timer, and git runs in flight (killed). Nothing
    /// starts or writes to a clone afterwards; an operation already past its last check may still be finishing its vault write:
    /// `idle()` resolves once it has (shutdown awaits it last, bounded).
    pub fn stop(&self) {
        if self.stopped.get() {
            return;
        }
        self.stopped.set(true);
        let subscription = self.unsubscribe.borrow_mut().take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
        self.deactivate();
        self.abort.abort();
    }

    /// Resolves once no operation, reconcile or check is in flight (tests; shutdown).
    pub async fn idle(&self) {
        loop {
            let running: Vec<_> = self.inflight.borrow().values().cloned().collect();
            if running.is_empty() {
                return;
            }
            all_settled(running).await;
        }
    }

    /// Whether the plugin is on, as last heard.
    pub fn is_enabled(&self) -> bool {
        self.enabled.get()
    }

    /// On and not stopped: it may arm, run and write.
    fn live(&self) -> bool {
        self.enabled.get() && !self.stopped.get()
    }

    fn plugin_changed(self: &Rc<Self>, enabled: bool) {
        if self.stopped.get() || enabled == self.enabled.get() {
            return;
        }
        self.enabled.set(enabled);
        if enabled {
            let service = Rc::downgrade(self);
            let every = Rc::new(move || {
                if let Some(service) = service.upgrade() {
                    service.reconcile(true).detach();
                }
            });
            let interval = self.timers.set_interval(every, self.interval_ms);
            *self.interval.borrow_mut() = Some(interval);
            self.reconcile(true).detach();
        } else {
            self.deactivate();
        }
    }

    fn deactivate(&self) {
        self.enabled.set(false);
        let interval = self.interval.borrow_mut().take();
        if let Some(interval) = interval {
            self.timers.clear_interval(&interval);
        }
        self.clear_list_timer();
        for runtime in self.all_runtimes() {
            self.close_watches(&runtime);
            // Nothing keeps the states fresh while off: reads evaluate again.
            *runtime.evals.borrow_mut() = None;
        }
    }

    fn clear_list_timer(&self) {
        let timer = self.list_timer.borrow_mut().take();
        if let Some(timer) = timer {
            self.timers.clear_timeout(&timer);
        }
    }

    // -- reconcile triggers

    /// A workspace's projects were listed: a (debounced) light reconcile, so new clones get their files.
    pub fn notify_projects_listed(self: &Rc<Self>) {
        if !self.live() {
            return;
        }
        self.clear_list_timer();
        let service = Rc::downgrade(self);
        let fire = Rc::new(move || {
            if let Some(service) = service.upgrade() {
                *service.list_timer.borrow_mut() = None;
                service.reconcile(false).detach();
            }
        });
        let timer = self.timers.set_timeout(fire, self.list_debounce_ms);
        *self.list_timer.borrow_mut() = Some(timer);
    }

    /// A project was just created or cloned at `path`: its vault (if its repo has one in its workspace) is reconciled now, so the
    /// clone has its files when the create route answers. Never fails.
    pub async fn notify_project_created(self: &Rc<Self>, path: &str) {
        if !self.live() {
            return;
        }
        let (service, path) = (self.clone(), path.to_string());
        self.track(async move {
            if let Err(error) = service.reconcile_created(&path).await {
                service.logger.warn(&format!("secret-files: reconcile after a project create failed ({})", error_text(&error)));
            }
        })
        .await;
    }

    async fn reconcile_created(self: &Rc<Self>, path: &str) -> rt::Result<()> {
        let projects = (self.options.list_projects)().await?;
        let Some(project) = projects.iter().find(|candidate| candidate.path == path).cloned() else { return Ok(()) };
        let Some(repo_key) = project.repo_key.filter(|key| !key.is_empty()) else { return Ok(()) };
        if project.is_archived == Some(true) || self.options.store.get(&project.workspace, &repo_key).is_none() {
            return Ok(());
        }
        let runtime = self.runtime(&project.workspace, &repo_key);
        self.enqueue_refresh(&runtime, RefreshOptions { projects: Some(Rc::new(projects)), auto: true, ..Default::default() }).await
    }

    /// One reconcile pass over every vault: re-list projects, recompute, apply the automatic actions, prune unlisted clones, re-arm
    /// watchers, publish what changed. `full` (TS's default) re-runs the candidate scan and the tracked check in every clone; a
    /// light pass runs git only for clones it hasn't seen. Concurrent calls coalesce into one more pass. Runs from now, awaited or not.
    pub fn reconcile(self: &Rc<Self>, full: bool) -> Promise<()> {
        let running = self.reconciling.borrow().clone();
        if let Some(running) = running {
            self.reconcile_again.set(true);
            self.reconcile_full.set(self.reconcile_full.get() || full);
            return running;
        }
        self.reconcile_full.set(full);
        let service = self.clone();
        let run = self.track(async move {
            loop {
                service.reconcile_again.set(false);
                let pass_full = service.reconcile_full.replace(false);
                service.reconcile_once(pass_full).await;
                if !(service.reconcile_again.get() && service.live()) {
                    break;
                }
            }
            *service.reconciling.borrow_mut() = None;
        });
        // A pass with nothing to wait for is over by now.
        if !run.is_settled() {
            *self.reconciling.borrow_mut() = Some(run.clone());
        }
        run
    }

    async fn reconcile_once(self: &Rc<Self>, full: bool) {
        if !self.live() {
            return;
        }
        let projects = match (self.options.list_projects)().await {
            Ok(projects) => Rc::new(projects),
            Err(error) => {
                self.logger.warn(&format!("secret-files: could not list projects ({})", error_text(&error)));
                return;
            }
        };
        let mut vaults = IndexMap::new();
        for record in self.options.store.list() {
            vaults.insert(vault_key_of(&record.workspace, &record.repo_key), (record.workspace, record.repo_key));
        }
        for runtime in self.all_runtimes() {
            vaults.insert(vault_key_of(&runtime.workspace, &runtime.repo_key), (runtime.workspace.clone(), runtime.repo_key.clone()));
        }
        all_settled(vaults.into_values().map(|(workspace, repo_key)| {
            let runtime = self.runtime(&workspace, &repo_key);
            let options = RefreshOptions { projects: Some(projects.clone()), only: None, scan: full, git: full, auto: true };
            let (service, refresh) = (self.clone(), self.enqueue_refresh(&runtime, options));
            async move {
                if let Err(error) = refresh.await {
                    service.logger.warn(&format!("secret-files: reconcile of {workspace}/{repo_key} failed ({})", error_text(&error)));
                }
            }
        }))
        .await;
    }

    // -- reads. Their arguments are what a caller sent, checked here: `Null` is TS's `undefined`.

    /// Every vault's summary.
    pub async fn list(self: &Rc<Self>) -> rt::Result<SecretVaultsResponse> {
        let mut vaults = Vec::new();
        for record in self.options.store.list() {
            // A vault already gone when its turn comes fails the list; one that goes while queued is left out.
            match self.read(&record.workspace, &record.repo_key)?.await {
                Ok(detail) => vaults.push(detail.summary()),
                Err(error) if error.downcast_ref::<SecretFilesError>().is_some_and(|own| own.code == SecretFilesErrorCode::VaultNotFound) => {}
                Err(error) => return Err(error),
            }
        }
        sort::sort_by(&mut vaults, |a, b| {
            intl::locale_compare(&a.workspace, &b.workspace).then_with(|| intl::locale_compare(&a.repo_key, &b.repo_key))
        });
        Ok(SecretVaultsResponse { vaults })
    }

    /// One vault's detail (404 VAULT_NOT_FOUND). `get_vault("acme", "github.com/acme/engine")`, or the raw JSON values.
    pub async fn get_vault(self: &Rc<Self>, workspace: impl Into<Value>, repo_key: impl Into<Value>) -> rt::Result<SecretVaultDetail> {
        let (workspace, repo_key) = vault_id_of(Some(&workspace.into()), Some(&repo_key.into()))?;
        self.read(&workspace, &repo_key)?.await
    }

    /// Queues a read of one vault; fails at once when there is none.
    fn read(self: &Rc<Self>, workspace: &str, repo_key: &str) -> rt::Result<Promise<rt::Result<SecretVaultDetail>>> {
        // No runtime for a vault that doesn't exist (an arbitrary query must not grow the map).
        self.require_vault(workspace, repo_key)?;
        let runtime = self.runtime(workspace, repo_key);
        let service = self.clone();
        Ok(self.enqueue(&runtime.clone(), async move {
            let record = service.require_vault(&runtime.workspace, &runtime.repo_key)?;
            // While on, watchers and reconciles keep the evaluation fresh.
            if service.enabled.get() && runtime.evals.borrow().is_some() {
                let detail = service.detail_of(&runtime, &record);
                return Ok(service.publish_if_changed(&runtime, detail));
            }
            let projects = Rc::new((service.options.list_projects)().await?);
            let options = RefreshOptions { projects: Some(projects), only: None, scan: true, git: true, auto: false };
            service.refresh_vault(&runtime, options).await?.ok_or_else(vault_not_found)
        }))
    }

    /// The names-only compare of a clone's copy (left) against the vault's (right). `query`: an object with `workspace`, `repoKey`,
    /// `projectPath` and `path`.
    pub async fn compare(self: &Rc<Self>, query: &Value) -> rt::Result<SecretFileCompareResponse> {
        let (workspace, repo_key) = vault_id_of(query.get("workspace"), query.get("repoKey"))?;
        let path = path_of(query.get("path"))?;
        let project_path = query.get("projectPath").cloned();
        self.require_vault(&workspace, &repo_key)?;
        let runtime = self.runtime(&workspace, &repo_key);
        let service = self.clone();
        self.enqueue(&runtime, async move {
            let record = service.require_vault(&workspace, &repo_key)?;
            let file = record.files.iter().find(|candidate| candidate.path == path);
            let Some(current) = file.and_then(|file| file.versions.first()) else { return Err(not_managed(&path)) };
            let projects = (service.options.list_projects)().await?;
            let clone = service.resolve_clone(&workspace, &repo_key, project_path.as_ref(), &projects).await?;
            let read = service.files.read_clone_file(&clone.path, &path).await?;
            let left = match &read {
                CloneFileRead::Refused { refusal: why } => {
                    return Err(refusal(SecretFilesErrorCode::FileRefused, format!("{path} {} in {}.", refusal_text((*why).into()), clone.name)));
                }
                CloneFileRead::File { content, .. } => Some(content.as_slice()),
                CloneFileRead::Missing { .. } => None,
            };
            let right = service.options.store.read_content(&current.sha256).await?;
            // TS rebuilds the compare from its known fields so nothing else can ride along; the type has no others.
            let compare = compare_contents(left, Some(&right));
            let content_token = left.map(|content| service.token_of(&clone.path, &path, &sha256_of(content)));
            Ok(SecretFileCompareResponse { path, compare, content_token })
        })
        .await
    }

    /// The setup scan: every conventional candidate in every clone (plus the vault's managed files), or just `path` (one hand-typed
    /// path), with the clones' distinct copies as variants. `query`: an object with `workspace`, `repoKey` and perhaps `path`.
    pub async fn candidates(self: &Rc<Self>, query: &Value) -> rt::Result<SecretFileCandidatesResponse> {
        let (workspace, repo_key) = vault_id_of(query.get("workspace"), query.get("repoKey"))?;
        let single = match query.get("path") {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) if path.is_empty() => None,
            path => Some(new_path_of(path)?),
        };
        let runtime = self.runtime(&workspace, &repo_key);
        let service = self.clone();
        self.enqueue(&runtime.clone(), async move { service.scan(&runtime, single).await }).await
    }

    /// [`Self::candidates`], inside the vault's queue.
    async fn scan(self: &Rc<Self>, runtime: &Rc<VaultRuntime>, single: Option<String>) -> rt::Result<SecretFileCandidatesResponse> {
        /// A path's copy in one clone.
        #[derive(Clone)]
        enum Copy {
            Tracked,
            Read(CloneFileRead),
        }
        /// The clones holding one content.
        struct Group {
            project_paths: Vec<String>,
            mtime_ms: f64,
            content: Vec<u8>,
        }
        let (workspace, repo_key) = (runtime.workspace.clone(), runtime.repo_key.clone());
        let projects = (self.options.list_projects)().await?;
        let clones = clones_of(&projects, &workspace, &repo_key);
        let record = self.options.store.get(&workspace, &repo_key);
        let managed: IndexSet<String> = record.iter().flat_map(|record| &record.files).map(|file| file.path.clone()).collect();
        let excluded: IndexSet<String> = record.iter().flat_map(|record| &record.excluded).cloned().collect();

        let mut conventional = IndexSet::<String>::new();
        if single.is_none() {
            let found = all_settled(clones.iter().cloned().map(|clone| {
                let (service, runtime) = (self.clone(), runtime.clone());
                async move {
                    let found = service.files.scan_candidates(&clone.path, Some(service.abort.signal())).await.unwrap_or_default();
                    runtime.candidates.borrow_mut().insert(clone.path, found.clone());
                    found
                }
            }))
            .await;
            conventional.extend(found.into_iter().flatten());
        }
        let paths = Rc::new(match &single {
            Some(path) => vec![path.clone()],
            None => {
                let mut paths: Vec<String> = conventional.union(&managed).cloned().collect();
                sort::sort(&mut paths);
                paths
            }
        });

        // Per clone: which of `paths` git tracks, and each path's copy.
        let per_clone = all_settled(clones.iter().cloned().map(|clone| {
            let (service, paths) = (self.clone(), paths.clone());
            async move {
                // A git that can't tell what is tracked there: every path refused `unreadable` in that clone.
                let tracked = if paths.is_empty() {
                    Some(IndexSet::new())
                } else {
                    service.files.tracked_paths(&clone.path, &paths, Some(service.abort.signal())).await.ok()
                };
                let mut reads = IndexMap::new();
                for path in paths.iter() {
                    let copy = match &tracked {
                        None => Copy::Read(UNREADABLE),
                        Some(tracked) if tracked.contains(path) => Copy::Tracked,
                        Some(_) => Copy::Read(service.files.read_clone_file(&clone.path, path).await.unwrap_or(UNREADABLE)),
                    };
                    reads.insert(path.clone(), copy);
                }
                (clone, reads)
            }
        }))
        .await;

        let mut candidates = Vec::new();
        for path in paths.iter() {
            let mut refused = Vec::new();
            let mut groups = IndexMap::<String, Group>::new();
            for (clone, reads) in &per_clone {
                let project_path = clone.path.clone();
                match reads.get(path) {
                    None | Some(Copy::Read(CloneFileRead::Missing { .. })) => {}
                    Some(Copy::Tracked) => refused.push(SecretFileCandidateRefusal { project_path, refusal: SecretFileRefusal::Tracked }),
                    Some(Copy::Read(CloneFileRead::Refused { refusal })) => {
                        refused.push(SecretFileCandidateRefusal { project_path, refusal: (*refusal).into() });
                    }
                    Some(Copy::Read(CloneFileRead::File { content, mtime_ms, .. })) => {
                        let group = groups.entry(sha256_of(content)).or_insert_with(|| Group {
                            project_paths: Vec::new(),
                            mtime_ms: *mtime_ms,
                            content: content.clone(),
                        });
                        group.project_paths.push(project_path);
                        group.mtime_ms = group.mtime_ms.max(*mtime_ms);
                    }
                }
            }
            let mut ordered: Vec<Group> = groups.into_values().collect();
            sort::sort_by_num(&mut ordered, |a, b| b.mtime_ms - a.mtime_ms);
            let parsed: Option<Vec<_>> = ordered.iter().map(|group| parse_env(&group.content)).collect();
            // `Some` for `env`: every variant parses.
            let parsed = parsed.filter(|_| !ordered.is_empty());
            let mut variants = Vec::new();
            for (index, group) in ordered.into_iter().enumerate() {
                let key_count = parsed.as_ref().and_then(|parsed| parsed.get(index)).map(|env| env.len() as i64);
                variants.push(SecretFileVariant {
                    variant_id: format!("v{}", index + 1),
                    modified_at: Date::new(group.mtime_ms).to_iso_string()?,
                    key_count,
                    line_count: if key_count.is_none() { Some(line_count_of(&group.content)) } else { None },
                    project_paths: group.project_paths,
                });
            }
            candidates.push(SecretFileCandidate {
                path: path.clone(),
                conventional: conventional.contains(path) || (single.is_some() && is_conventional_secret_file_name(&path::basename(path))),
                managed: managed.contains(path),
                excluded: excluded.contains(path),
                format: if parsed.is_some() { SecretFileCandidateFormat::Env } else { SecretFileCandidateFormat::Lines },
                default_variant_id: variants.first().map(|variant| variant.variant_id.clone()),
                keys: parsed.map(|parsed| value_classes(&variants, &parsed)),
                variants,
                refused,
            });
        }
        let clones = clones.into_iter().map(|clone| SecretFileCandidateClone { project_path: clone.path, project_name: clone.name }).collect();
        Ok(SecretFileCandidatesResponse { workspace, repo_key, clones, candidates })
    }

    // -- mutations. `request` is the raw body: a malformed one is a `SecretFilesError`.

    /// Create the vault (or add files to it): each file's first version from its source. `request`: a `SetupSecretVaultRequest`.
    pub async fn setup(self: &Rc<Self>, request: &Value, actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        let (workspace, repo_key) = vault_id_of(request.get("workspace"), request.get("repoKey"))?;
        let files = file_sources_of(request.get("files"), "files")?;
        let excluded = path_list_of(request.get("excluded"), "excluded")?.unwrap_or_default();
        disjoint([files.iter().map(|file| &file.path).collect(), excluded.iter().collect()])?;
        self.require_writable()?;
        let runtime = self.runtime(&workspace, &repo_key);
        let service = self.clone();
        self.enqueue(&runtime.clone(), async move {
            service.require_writable()?;
            let projects = Rc::new((service.options.list_projects)().await?);
            if clones_of(&projects, &workspace, &repo_key).is_empty() {
                return Err(refusal(SecretFilesErrorCode::InvalidClone, "No project in this workspace is a clone of that repo."));
            }
            let existing = service.options.store.get(&workspace, &repo_key);
            let managed: IndexSet<String> = existing.into_iter().flat_map(|record| record.files).map(|file| file.path).collect();
            // Re-running setup adds files; a file the vault already manages keeps its versions.
            let added: Vec<_> = files.into_iter().filter(|file| !managed.contains(&file.path)).collect();
            if managed.len() + added.len() > SECRET_FILES_MAX_PER_VAULT {
                return Err(too_many_files());
            }
            let sources = service.source_contents(&workspace, &repo_key, &added, &projects).await?;
            let stamp = (service.now)().to_iso_string()?;
            let (owner, key) = (workspace.clone(), repo_key.clone());
            let mutate: VaultMutate = Box::new(move |current, tx| {
                Box::pin(async move {
                    let mut next = current.unwrap_or_else(|| VaultRecord {
                        workspace: owner,
                        repo_key: key,
                        created_at: stamp.clone(),
                        updated_at: stamp.clone(),
                        ..Default::default()
                    });
                    for source in sources {
                        if next.files.iter().any(|file| file.path == source.path) {
                            continue;
                        }
                        let version = tx.put_content(&source.content, &updated_by_of(&actor, &source.clone.name)).await?;
                        next.files.push(VaultFileRecord { path: source.path, versions: vec![version], extra: Map::new() });
                    }
                    let all: IndexSet<String> = next.excluded.drain(..).chain(excluded).collect();
                    next.excluded = all.into_iter().filter(|path| !next.files.iter().any(|file| &file.path == path)).collect();
                    next.updated_at = stamp;
                    Ok(Some(next))
                })
            });
            service.options.store.clone().update(&workspace, &repo_key, mutate).await?;
            let options = RefreshOptions { projects: Some(projects), only: None, scan: true, git: true, auto: true };
            service.refresh_vault(&runtime, options).await?.ok_or_else(vault_not_found)
        })
        .await
    }

    /// Add, exclude, include or stop managing files (`request`: an `UpdateSecretFilesRequest`). A file that stops being managed
    /// (unmanage, or an exclude of a managed file) is RETIRED: it stops syncing, clones keep their copies, and the vault keeps its
    /// version history (`VaultRecord::retired`, for manual recovery). Adding the path again starts a new history from its source;
    /// the retired one is kept (a later retirement of the same path merges both, newest first, capped at the history limit).
    pub async fn update_files(self: &Rc<Self>, request: &Value, actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        let (workspace, repo_key) = vault_id_of(request.get("workspace"), request.get("repoKey"))?;
        let add = match request.get("add") {
            None => None,
            add => Some(file_sources_of(add, "add")?),
        };
        let exclude = path_list_of(request.get("exclude"), "exclude")?;
        let include = path_list_of(request.get("include"), "include")?;
        let unmanage = path_list_of(request.get("unmanage"), "unmanage")?;
        if add.is_none() && exclude.is_none() && include.is_none() && unmanage.is_none() {
            return Err(invalid("Nothing to change."));
        }
        let (add, exclude) = (add.unwrap_or_default(), exclude.unwrap_or_default());
        let (include, unmanage) = (include.unwrap_or_default(), unmanage.unwrap_or_default());
        disjoint([add.iter().map(|file| &file.path).collect(), exclude.iter().collect(), include.iter().collect(), unmanage.iter().collect()])?;
        self.require_writable()?;
        self.require_vault(&workspace, &repo_key)?;
        let runtime = self.runtime(&workspace, &repo_key);
        let service = self.clone();
        self.enqueue(&runtime.clone(), async move {
            service.require_writable()?;
            let record = service.require_vault(&workspace, &repo_key)?;
            let managed: IndexSet<String> = record.files.iter().map(|file| file.path.clone()).collect();
            if let Some(path) = unmanage.iter().find(|path| !managed.contains(*path)) {
                return Err(not_managed(path));
            }
            let removed: IndexSet<String> = unmanage.iter().chain(exclude.iter().filter(|path| managed.contains(*path))).cloned().collect();
            let added: Vec<_> = add.into_iter().filter(|file| !managed.contains(&file.path)).collect();
            if managed.len() - removed.len() + added.len() > SECRET_FILES_MAX_PER_VAULT {
                return Err(too_many_files());
            }
            let projects = Rc::new((service.options.list_projects)().await?);
            let sources = service.source_contents(&workspace, &repo_key, &added, &projects).await?;
            let stamp = (service.now)().to_iso_string()?;
            let mutate: VaultMutate = Box::new(move |current, tx| {
                Box::pin(async move {
                    let mut current = current.ok_or_else(vault_not_found)?;
                    let (retiring, kept): (Vec<_>, Vec<_>) = current.files.drain(..).partition(|file| removed.contains(&file.path));
                    if !retiring.is_empty() {
                        current.retired = Some(retire(current.retired.take().unwrap_or_default(), retiring));
                    }
                    current.files = kept;
                    for clone in current.clones.values_mut() {
                        for path in &removed {
                            clone.baselines.shift_remove(path);
                        }
                    }
                    for source in sources {
                        if current.files.iter().any(|file| file.path == source.path) {
                            continue;
                        }
                        let version = tx.put_content(&source.content, &updated_by_of(&actor, &source.clone.name)).await?;
                        current.files.push(VaultFileRecord { path: source.path, versions: vec![version], extra: Map::new() });
                    }
                    let all: IndexSet<String> = current.excluded.drain(..).chain(exclude).collect();
                    let stays = |path: &String| !include.contains(path) && !current.files.iter().any(|file| &file.path == path);
                    current.excluded = all.into_iter().filter(stays).collect();
                    current.updated_at = stamp;
                    Ok(Some(current))
                })
            });
            service.options.store.clone().update(&workspace, &repo_key, mutate).await?;
            let options = RefreshOptions { projects: Some(projects), only: None, scan: true, git: true, auto: true };
            service.refresh_vault(&runtime, options).await?.ok_or_else(vault_not_found)
        })
        .await
    }

    /// Push (clone → vault): each selected `modified` file becomes the vault's new version and that clone's baseline; every
    /// `synced`/`outdated` clone is then updated, other `modified` ones stay flagged against the new version. `deleted` files are
    /// never pushed. `request`: a `SecretFilesCloneRequest`.
    pub async fn push(self: &Rc<Self>, request: &Value, actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        let (workspace, repo_key) = vault_id_of(request.get("workspace"), request.get("repoKey"))?;
        let selection = path_list_of(request.get("files"), "files")?;
        let expect = expect_of(request.get("expect"))?;
        let project_path = request.get("projectPath").cloned();
        self.require_writable()?;
        self.require_vault(&workspace, &repo_key)?;
        let runtime = self.runtime(&workspace, &repo_key);
        let service = self.clone();
        self.enqueue(&runtime.clone(), async move {
            service.require_writable()?;
            let record = Rc::new(service.require_vault(&workspace, &repo_key)?);
            let projects = Rc::new((service.options.list_projects)().await?);
            let source = service.resolve_clone(&workspace, &repo_key, project_path.as_ref(), &projects).await?;
            require_managed(&record, selection.iter().flatten())?;
            require_managed(&record, expect.iter().flat_map(IndexMap::keys))?;
            let clones = clones_of(&projects, &workspace, &repo_key);
            *runtime.clones.borrow_mut() = clones.clone();
            // Fresh states for every clone, before the vault moves.
            let evaluated = all_settled(clones.iter().cloned().map(|clone| {
                let (service, runtime, record) = (service.clone(), runtime.clone(), record.clone());
                async move {
                    let tracked = service.refresh_tracked(&runtime, &clone.path, &record).await;
                    let evals = service.evaluate_clone(&clone, &record, &tracked).await;
                    (clone.path, evals)
                }
            }))
            .await;
            let mut evals: CloneEvals = evaluated.into_iter().collect();
            let source_evals = evals.entry(source.path.clone()).or_default();
            let mut contents = Vec::new();
            for file in wanted_files(&record, selection.as_ref()) {
                let Some(evaluated) = source_evals.get(&file.path).filter(|evaluated| evaluated.state == SecretFileState::Modified) else { continue };
                let read = service.files.read_clone_file(&source.path, &file.path).await.unwrap_or(UNREADABLE);
                let sha = sha_of_read(&read);
                if sha.is_none() || sha != evaluated.sha256 {
                    // Changed since the evaluation: these bytes are what the source has now.
                    let baseline = record.clones.get(&source.path).and_then(|clone| clone.baselines.get(&file.path));
                    let now = FileEval::of(file, &read, baseline.map(String::as_str), sha);
                    let state = now.state;
                    source_evals.insert(file.path.clone(), now);
                    if state != SecretFileState::Modified {
                        continue;
                    }
                }
                if let CloneFileRead::File { content, .. } = read {
                    contents.push((file.path.clone(), content));
                }
            }
            let tokens = service.tokens_of(&source.path, source_evals);
            // This evaluation is the vault's current one from here on, also when the push is refused below.
            service.keep_evaluation(&runtime, &record, evals.clone(), true);
            // Against the very bytes pushed (else this evaluation's read): what the caller saw, or nothing moves.
            if let Some(expect) = &expect {
                require_expected(&source, expect, &tokens)?;
            }
            if contents.is_empty() {
                return Err(refusal(
                    SecretFilesErrorCode::NothingToPush,
                    format!("No selected file differs from the vault in {}.", source.name),
                ));
            }

            let stamp = (service.now)().to_iso_string()?;
            let mutate: VaultMutate = Box::new(move |current, tx| {
                Box::pin(async move {
                    let mut current = current.ok_or_else(vault_not_found)?;
                    for (path, content) in contents {
                        let Some(file) = current.files.iter_mut().find(|candidate| candidate.path == path) else { continue };
                        let Some(previous) = file.versions.first().map(|version| version.id.clone()) else { continue };
                        // A synced clone the reconcile hasn't stamped yet must read as `outdated` (not `modified`) once the vault
                        // moves on: stamp its baseline with the version it holds.
                        for clone in &clones {
                            let state = evals.get(&clone.path).and_then(|evals| evals.get(&path)).map(|evaluated| evaluated.state);
                            if clone.path == source.path || state != Some(SecretFileState::Synced) {
                                continue;
                            }
                            current.clones.entry(clone.path.clone()).or_default().baselines.insert(path.clone(), previous.clone());
                        }
                        let version = tx.put_content(&content, &updated_by_of(&actor, &source.name)).await?;
                        let id = version.id.clone();
                        file.versions.retain(|candidate| candidate.id != id);
                        file.versions.insert(0, version);
                        current.clones.entry(source.path.clone()).or_default().baselines.insert(path, id);
                    }
                    current.updated_at = stamp;
                    Ok(Some(current))
                })
            });
            service.options.store.clone().update(&workspace, &repo_key, mutate).await?;
            // The automatic `outdated` update carries the new version to every clone that had the old one.
            let options = RefreshOptions { projects: Some(projects), auto: true, ..Default::default() };
            service.refresh_vault(&runtime, options).await?.ok_or_else(vault_not_found)
        })
        .await
    }

    /// Reset (vault → clone): overwrite the clone's `modified`/`deleted`/`outdated`/`missing` files. `request`: a
    /// `SecretFilesCloneRequest`.
    pub async fn reset(self: &Rc<Self>, request: &Value, _actor: SecretFilesActor) -> rt::Result<SecretVaultDetail> {
        let (workspace, repo_key) = vault_id_of(request.get("workspace"), request.get("repoKey"))?;
        let selection = path_list_of(request.get("files"), "files")?;
        let expect = expect_of(request.get("expect"))?;
        let project_path = request.get("projectPath").cloned();
        self.require_writable()?;
        self.require_vault(&workspace, &repo_key)?;
        let runtime = self.runtime(&workspace, &repo_key);
        let service = self.clone();
        self.enqueue(&runtime.clone(), async move {
            service.require_writable()?;
            let record = service.require_vault(&workspace, &repo_key)?;
            let projects = Rc::new((service.options.list_projects)().await?);
            let clone = service.resolve_clone(&workspace, &repo_key, project_path.as_ref(), &projects).await?;
            require_managed(&record, selection.iter().flatten())?;
            require_managed(&record, expect.iter().flat_map(IndexMap::keys))?;
            let tracked = service.refresh_tracked(&runtime, &clone.path, &record).await;
            let evals = service.evaluate_clone(&clone, &record, &tracked).await;
            // This evaluation is the clone's current one from here on, also when the reset is refused below.
            service.keep_evaluation(&runtime, &record, CloneEvals::from([(clone.path.clone(), evals.clone())]), false);
            // Against the copies this evaluation just read (the bytes about to be overwritten), before any write.
            if let Some(expect) = &expect {
                require_expected(&clone, expect, &service.tokens_of(&clone.path, &evals))?;
            }
            let mut written: Vec<(String, String)> = Vec::new();
            for file in &record.files {
                if selection.as_ref().is_some_and(|wanted| !wanted.contains(&file.path)) {
                    continue;
                }
                let (Some(current), Some(evaluated)) = (file.versions.first(), evals.get(&file.path)) else { continue };
                if !RESETTABLE.contains(&evaluated.state) {
                    continue;
                }
                let content = service.options.store.read_content(&current.sha256).await?;
                // Re-read right before the write: the copy must still be the one evaluated (and so the one `expect` named). A copy
                // that wasn't there is created, never replaces one made meanwhile.
                let missing = evaluated.sha256.is_none();
                let mut unchanged = service.is_unchanged(&clone, evaluated, missing).await;
                if unchanged {
                    let mode = if missing { None } else { evaluated.mode };
                    if let Err(error) = service.files.write_clone_file(&clone.path, &file.path, &content, mode, service.write_options(missing)).await {
                        if !already_there(&error) {
                            service.logger.warn(&format!("secret-files: could not reset {} in {} ({})", file.path, clone.name, error_text(&error)));
                            return Err(refusal(SecretFilesErrorCode::SecretFilesError, format!("Could not write {} in {}.", file.path, clone.name)));
                        }
                        unchanged = false;
                    }
                }
                if !unchanged {
                    // Edited meanwhile: left as it is. What was already reset keeps its baseline; the clone is evaluated again (and
                    // published) so the caller sees the copy it now has.
                    let done = if written.is_empty() {
                        String::new()
                    } else {
                        let paths: Vec<&str> = written.iter().map(|(path, _)| path.as_str()).collect();
                        format!(" ({} {} reset)", paths.join(", "), if written.len() == 1 { "was" } else { "were" })
                    };
                    if !written.is_empty() {
                        let changes = vec![BaselineChange { clone_path: clone.path.clone(), entries: written }];
                        service.set_baselines(&workspace, &repo_key, changes, None).await?;
                    }
                    let options = RefreshOptions { projects: Some(projects), only: Some(clone.path.clone()), auto: true, ..Default::default() };
                    service.refresh_vault(&runtime, options).await?;
                    return Err(refusal(
                        SecretFilesErrorCode::ContentChanged,
                        format!("{} changed in {} while it was being reset; it was left as it is{done}.", file.path, clone.name),
                    ));
                }
                written.push((file.path.clone(), current.id.clone()));
            }
            if !written.is_empty() {
                let changes = vec![BaselineChange { clone_path: clone.path.clone(), entries: written }];
                service.set_baselines(&workspace, &repo_key, changes, None).await?;
            }
            let options = RefreshOptions { projects: Some(projects), auto: true, ..Default::default() };
            service.refresh_vault(&runtime, options).await?.ok_or_else(vault_not_found)
        })
        .await
    }

    /// Delete the vault. Clone files are left as they are.
    pub async fn delete_vault(self: &Rc<Self>, workspace: impl Into<Value>, repo_key: impl Into<Value>) -> rt::Result<()> {
        let (workspace, repo_key) = vault_id_of(Some(&workspace.into()), Some(&repo_key.into()))?;
        self.require_writable()?;
        self.require_vault(&workspace, &repo_key)?;
        let runtime = self.runtime(&workspace, &repo_key);
        let service = self.clone();
        self.enqueue(&runtime.clone(), async move {
            service.require_writable()?;
            service.require_vault(&workspace, &repo_key)?;
            service.options.store.clone().update(&workspace, &repo_key, Box::new(|_, _| Box::pin(async { Ok(None) }))).await?;
            service.drop_runtime(&runtime, true);
            Ok(())
        })
        .await
    }

    // -- internals: operations

    fn require_writable(&self) -> rt::Result<()> {
        if !self.live() {
            return Err(refusal(SecretFilesErrorCode::SecretFilesDisabled, "The Secret files plugin is off."));
        }
        if !self.options.store.writable() {
            let blocked = SecretVaultStoreError::new(SecretVaultStoreErrorCode::SecretFilesUnavailable, "");
            return Err(to_secret_files_error(&blocked.into()).into());
        }
        Ok(())
    }

    fn require_vault(&self, workspace: &str, repo_key: &str) -> rt::Result<VaultRecord> {
        self.options.store.get(workspace, repo_key).ok_or_else(vault_not_found)
    }

    /// `project_path` as one of the vault's clones: a listed, non-archived project of that workspace and repo, after realpath.
    async fn resolve_clone(
        &self,
        workspace: &str,
        repo_key: &str,
        project_path: Option<&Value>,
        projects: &[SecretFilesProject],
    ) -> rt::Result<SecretFilesProject> {
        let refuse = || refusal(SecretFilesErrorCode::InvalidClone, "That project is not a clone of this repo in this workspace.");
        let project_path = text_of(project_path).filter(|path| !path.is_empty()).ok_or_else(refuse)?;
        let clones = clones_of(projects, workspace, repo_key);
        if let Some(exact) = clones.iter().find(|clone| clone.path == project_path) {
            return Ok(exact.clone());
        }
        let real = (self.realpath)(project_path.into()).await.map_err(|_| refuse())?;
        for clone in clones {
            if (self.realpath)(clone.path.clone()).await.is_ok_and(|path| path == real) {
                return Ok(clone);
            }
        }
        Err(refuse())
    }

    /// Each added file's first content, read from its source (refused / missing sources refused).
    async fn source_contents(
        &self,
        workspace: &str,
        repo_key: &str,
        files: &[SecretFileToManage],
        projects: &[SecretFilesProject],
    ) -> rt::Result<Vec<SourceContent>> {
        let mut out = Vec::new();
        for SecretFileToManage { path, source } in files {
            match source {
                SecretFileSource::Merge { primary, .. } => {
                    let primary = self.resolve_clone(workspace, repo_key, Some(&primary.as_str().into()), projects).await?;
                    let primary_content = self.read_source(&primary, path).await?;
                    let mut others = Vec::new();
                    for clone in clones_of(projects, workspace, repo_key) {
                        if clone.path == primary.path {
                            continue;
                        }
                        // A clone where git can't tell whether the file is tracked contributes nothing.
                        let tracked = self.files.tracked_paths(&clone.path, std::slice::from_ref(path), Some(self.abort.signal())).await;
                        if tracked.map_or(true, |tracked| tracked.contains(path)) {
                            continue;
                        }
                        if let Ok(CloneFileRead::File { content, .. }) = self.files.read_clone_file(&clone.path, path).await {
                            others.push(content);
                        }
                    }
                    let Some(content) = merge_env_contents(&primary_content, &others) else {
                        return Err(refusal(
                            SecretFilesErrorCode::NotEnvFormat,
                            format!("{path} is not a KEY=VALUE file in every project, so it can't be merged."),
                        ));
                    };
                    out.push(SourceContent { path: path.clone(), content, clone: primary });
                }
                SecretFileSource::Clone { project_path } => {
                    let clone = self.resolve_clone(workspace, repo_key, Some(&project_path.as_str().into()), projects).await?;
                    out.push(SourceContent { path: path.clone(), content: self.read_source(&clone, path).await?, clone });
                }
            }
        }
        Ok(out)
    }

    async fn read_source(&self, clone: &SecretFilesProject, path: &str) -> rt::Result<Vec<u8>> {
        let name = &clone.name;
        let refused = |message: String| Err(refusal(SecretFilesErrorCode::FileRefused, message));
        let Ok(tracked) = self.files.tracked_paths(&clone.path, &[path.to_string()], Some(self.abort.signal())).await else {
            let why = refusal_text(SecretFileRefusal::Unreadable);
            return refused(format!("{path} {why} in {name}: git could not tell whether it is tracked."));
        };
        if tracked.contains(path) {
            return refused(format!("{path} {} in {name}.", refusal_text(SecretFileRefusal::Tracked)));
        }
        match self.files.read_clone_file(&clone.path, path).await.unwrap_or(UNREADABLE) {
            CloneFileRead::Refused { refusal } => refused(format!("{path} {} in {name}.", refusal_text(refusal.into()))),
            CloneFileRead::Missing { .. } => Err(refusal(SecretFilesErrorCode::SourceMissing, format!("{name} has no {path}."))),
            CloneFileRead::File { content, .. } => Ok(content),
        }
    }

    /// Ask git which of the record's paths it tracks in a clone. On a failure keep what was known (nothing is stored when nothing
    /// was: a later check asks again, see [`TRACKED_RETRY_MS`]).
    async fn refresh_tracked(&self, runtime: &VaultRuntime, clone_path: &str, record: &VaultRecord) -> TrackedState {
        let paths: Vec<String> = record.files.iter().map(|file| file.path.clone()).collect();
        match self.files.tracked_paths(clone_path, &paths, Some(self.abort.signal())).await {
            Ok(tracked) => {
                let state = TrackedState { tracked, checked: paths.into_iter().collect() };
                runtime.tracked.borrow_mut().insert(clone_path.into(), state.clone());
                runtime.tracked_failed_at.borrow_mut().shift_remove(clone_path);
                state
            }
            Err(error) => {
                if !self.stopped.get() {
                    self.logger.warn(&format!(
                        "secret-files: git could not tell which files are tracked in {clone_path} ({}); files it was never asked about are not written there",
                        error_text(&error)
                    ));
                }
                let now = (self.now)().get_time();
                runtime.tracked_failed_at.borrow_mut().insert(clone_path.into(), now);
                runtime.tracked.borrow().get(clone_path).cloned().unwrap_or_default()
            }
        }
    }

    /// Whether a light check should ask git about a clone: it never answered for every managed path, and its last failure (if any)
    /// is [`TRACKED_RETRY_MS`] old.
    fn tracked_retry_due(&self, runtime: &VaultRuntime, clone_path: &str, record: &VaultRecord) -> bool {
        let known = |state: &TrackedState| record.files.iter().all(|file| state.checked.contains(&file.path));
        if runtime.tracked.borrow().get(clone_path).is_some_and(known) {
            return false;
        }
        let failed_at = runtime.tracked_failed_at.borrow().get(clone_path).copied();
        failed_at.is_none_or(|failed_at| (self.now)().get_time() - failed_at >= TRACKED_RETRY_MS as f64)
    }

    /// An action's fresh evaluation (`all`: of every clone; else of some) as the vault's current one, published when the detail
    /// changed. Without a current evaluation, a partial one is not kept (the next read evaluates everything).
    fn keep_evaluation(&self, runtime: &VaultRuntime, record: &VaultRecord, evals: CloneEvals, all: bool) {
        {
            let mut kept = runtime.evals.borrow_mut();
            match kept.as_mut() {
                _ if all => *kept = Some(evals),
                Some(kept) => kept.extend(evals),
                None => return,
            }
        }
        self.publish_if_changed(runtime, self.detail_of(runtime, record));
    }

    async fn evaluate_clone(&self, clone: &SecretFilesProject, record: &VaultRecord, tracked: &TrackedState) -> IndexMap<String, FileEval> {
        let mut out = IndexMap::new();
        let baselines = record.clones.get(&clone.path).map(|clone| &clone.baselines);
        for file in &record.files {
            // Fail closed: a path git never answered for may be tracked, so it is refused, never written.
            let evaluated = if !tracked.checked.contains(&file.path) {
                FileEval::refused(&file.path, SecretFileRefusal::Unreadable)
            } else if tracked.tracked.contains(&file.path) {
                FileEval::refused(&file.path, SecretFileRefusal::Tracked)
            } else {
                let read = self.files.read_clone_file(&clone.path, &file.path).await.unwrap_or(UNREADABLE);
                let baseline = baselines.and_then(|baselines| baselines.get(&file.path));
                FileEval::of(file, &read, baseline.map(String::as_str), sha_of_read(&read))
            };
            out.insert(file.path.clone(), evaluated);
        }
        out
    }

    /// Whether a clone's copy, read again, is still the one evaluated: right before a write, an edit (or a new file) since wins.
    /// `missing`: it wasn't there.
    async fn is_unchanged(&self, clone: &SecretFilesProject, evaluated: &FileEval, missing: bool) -> bool {
        match self.files.read_clone_file(&clone.path, &evaluated.path).await {
            Ok(CloneFileRead::Missing { parent_exists }) => missing && parent_exists,
            Ok(CloneFileRead::File { content, .. }) => !missing && evaluated.sha256.as_deref() == Some(&sha256_of(&content)),
            _ => false,
        }
    }

    /// Record baselines (each only while that file's current version is still the one written), and with `listed` (a full listing's
    /// clone paths of this repo) mark unlisted clones / prune them after the grace period (see [`UNLISTED_CLONE_GRACE_MS`]) /
    /// unmark listed ones.
    async fn set_baselines(
        self: &Rc<Self>,
        workspace: &str,
        repo_key: &str,
        changes: Vec<BaselineChange>,
        listed: Option<IndexSet<String>>,
    ) -> rt::Result<()> {
        let service = self.clone();
        let mutate: VaultMutate = Box::new(move |current, _tx| {
            Box::pin(async move {
                let Some(mut current) = current else { return Ok(None) };
                for BaselineChange { clone_path, entries } in changes {
                    for (path, version_id) in entries {
                        let file = current.files.iter().find(|candidate| candidate.path == path);
                        if file.and_then(|file| file.versions.first()).is_none_or(|version| version.id != version_id) {
                            continue;
                        }
                        current.clones.entry(clone_path.clone()).or_default().baselines.insert(path, version_id);
                    }
                }
                if let Some(listed) = listed {
                    service.apply_listing(&mut current, &listed)?;
                }
                Ok(Some(current))
            })
        });
        self.options.store.clone().update(workspace, repo_key, mutate).await?;
        Ok(())
    }

    /// Whether `apply_listing` would change the record.
    fn listing_changes(&self, record: &VaultRecord, listed: &IndexSet<String>) -> rt::Result<bool> {
        let mut probe = VaultRecord { clones: record.clones.clone(), ..Default::default() };
        self.apply_listing(&mut probe, listed)?;
        Ok(probe.clones != record.clones)
    }

    fn apply_listing(&self, record: &mut VaultRecord, listed: &IndexSet<String>) -> rt::Result<()> {
        let now = (self.now)();
        let mut pruned = Vec::new();
        for (clone_path, clone) in &mut record.clones {
            if listed.contains(clone_path) {
                clone.unlisted_at = None;
                continue;
            }
            let Some(unlisted_at) = &clone.unlisted_at else {
                clone.unlisted_at = Some(now.to_iso_string()?);
                continue;
            };
            let since = date::parse(unlisted_at);
            if !since.is_finite() || now.get_time() - since >= self.unlisted_grace_ms as f64 {
                pruned.push(clone_path.clone());
            }
        }
        for clone_path in pruned {
            record.clones.shift_remove(&clone_path);
        }
        Ok(())
    }

    /// Options for every clone write: the clone root must stay inside the workspaces root.
    fn write_options(&self, create_only: bool) -> WriteCloneFileOptions {
        let root = self.options.workspaces_root.as_ref().map(|root| root());
        WriteCloneFileOptions { create_only, contained_in: root.filter(|root| !root.is_empty()) }
    }

    /// A clone copy's content token: a keyed digest (per-process secret) of the clone, the path and the content hash; it changes
    /// with the content and reveals nothing about it.
    fn token_of(&self, clone_path: &str, path: &str, sha256: &str) -> String {
        let digest = crypto::hmac_sha256(&self.token_key).update(clone_path).update("\0").update(path).update("\0").update(sha256);
        let mut token = digest.digest_base64url();
        token.truncate(22);
        token
    }

    /// Per managed path, the token of the clone's copy as evaluated: `Some(None)` when it has none, `None` when it can't be told
    /// (refused).
    fn tokens_of(&self, clone_path: &str, evals: &IndexMap<String, FileEval>) -> IndexMap<String, Option<Option<String>>> {
        let token = |(path, evaluated): (&String, &FileEval)| {
            let token = match &evaluated.sha256 {
                Some(sha256) => Some(Some(self.token_of(clone_path, path, sha256))),
                None if evaluated.state == SecretFileState::Refused => None,
                None => Some(None),
            };
            (path.clone(), token)
        };
        evals.iter().map(token).collect()
    }

    /// Recompute a vault (all clones, or `only` one), apply the automatic actions, prune, publish when the detail changed, and
    /// re-arm the watchers. Runs inside the vault's queue. `None`: no vault.
    async fn refresh_vault(self: &Rc<Self>, runtime: &Rc<VaultRuntime>, options: RefreshOptions) -> rt::Result<Option<SecretVaultDetail>> {
        let (workspace, repo_key) = (runtime.workspace.as_str(), runtime.repo_key.as_str());
        let store = &self.options.store;
        let Some(record) = store.get(workspace, repo_key) else {
            let announce = runtime.last_published.borrow().is_some();
            self.drop_runtime(runtime, announce);
            return Ok(None);
        };
        let mut listed_paths = None;
        if let Some(projects) = &options.projects {
            let clones = clones_of(projects, workspace, repo_key);
            let of_repo = |project: &&SecretFilesProject| project.workspace == workspace && project.repo_key.as_deref() == Some(repo_key);
            listed_paths = Some(projects.iter().filter(of_repo).map(|project| project.path.clone()).collect::<IndexSet<_>>());
            let live: IndexSet<&str> = clones.iter().map(|clone| clone.path.as_str()).collect();
            runtime.tracked.borrow_mut().retain(|path, _| live.contains(path.as_str()));
            runtime.tracked_failed_at.borrow_mut().retain(|path, _| live.contains(path.as_str()));
            runtime.candidates.borrow_mut().retain(|path, _| live.contains(path.as_str()));
            *runtime.clones.borrow_mut() = clones;
        }
        // A one-clone check needs the others' states already: without them it is a full refresh.
        let only = options.only.filter(|only| !only.is_empty() && runtime.evals.borrow().is_some());
        let targets: Vec<_> = runtime.clones.borrow().iter().filter(|clone| only.as_ref().is_none_or(|only| &clone.path == only)).cloned().collect();
        let snapshot = Rc::new(record);
        let (scan, git) = (options.scan, options.git);
        let mut evaluated = all_settled(targets.into_iter().map(|clone| {
            let (service, runtime, snapshot) = (self.clone(), runtime.clone(), snapshot.clone());
            async move {
                // A light check asks git only for a clone it never fully answered for (backed off after a failure).
                let tracked = if git || service.tracked_retry_due(&runtime, &clone.path, &snapshot) {
                    service.refresh_tracked(&runtime, &clone.path, &snapshot).await
                } else {
                    runtime.tracked.borrow().get(&clone.path).cloned().unwrap_or_default()
                };
                let scanned = runtime.candidates.borrow().contains_key(&clone.path);
                if scan || !scanned {
                    let found = service.files.scan_candidates(&clone.path, Some(service.abort.signal())).await.unwrap_or_default();
                    runtime.candidates.borrow_mut().insert(clone.path.clone(), found);
                }
                let evals = service.evaluate_clone(&clone, &snapshot, &tracked).await;
                (clone, evals)
            }
        }))
        .await;

        // §4's automatic actions, only while on; re-checked before every write, so turning the plugin off (or stopping) during a
        // pass stops it there.
        let mut changes = Vec::new();
        if options.auto && self.live() && store.writable() {
            // By sha256; `None`: can't be read (logged once).
            let mut contents = IndexMap::<String, Option<Rc<Vec<u8>>>>::new();
            for (clone, evals) in &mut evaluated {
                let mut entries = Vec::new();
                let baselines = snapshot.clones.get(&clone.path).map(|clone| &clone.baselines);
                for file in &snapshot.files {
                    let (Some(current), Some(evaluated)) = (file.versions.first(), evals.get(&file.path)) else { continue };
                    if evaluated.state == SecretFileState::Synced {
                        if baselines.and_then(|baselines| baselines.get(&file.path)) != Some(&current.id) {
                            entries.push((file.path.clone(), current.id.clone()));
                        }
                        continue;
                    }
                    let missing = match evaluated.state {
                        SecretFileState::Missing => true,
                        SecretFileState::Outdated => false,
                        _ => continue,
                    };
                    let content = match contents.get(&current.sha256) {
                        Some(content) => content.clone(),
                        None => {
                            let content = match store.read_content(&current.sha256).await {
                                Ok(content) => Some(Rc::new(content)),
                                Err(error) => {
                                    self.logger.warn(&format!(
                                        "secret-files: a vault version of {workspace}/{repo_key} can't be read ({})",
                                        error_text(&error)
                                    ));
                                    None
                                }
                            };
                            contents.insert(current.sha256.clone(), content.clone());
                            content
                        }
                    };
                    let Some(content) = content else { continue };
                    // Re-read right before the write: an edit (or a new file) since the evaluation wins.
                    if !self.is_unchanged(clone, evaluated, missing).await || !self.live() {
                        continue;
                    }
                    let mode = evaluated.mode;
                    // A missing copy is created, never replaces: a file the user made since the re-read wins.
                    let options = self.write_options(missing);
                    if let Err(error) = self.files.write_clone_file(&clone.path, &file.path, &content, if missing { None } else { mode }, options).await {
                        // `exists`: the clone's own new file; the watcher's check evaluates it.
                        if !already_there(&error) {
                            self.logger.warn(&format!("secret-files: could not write {} in {} ({})", file.path, clone.name, error_text(&error)));
                        }
                        continue;
                    }
                    let synced =
                        FileEval { path: file.path.clone(), state: SecretFileState::Synced, refusal: None, sha256: Some(current.sha256.clone()), mode };
                    evals.insert(file.path.clone(), synced);
                    entries.push((file.path.clone(), current.id.clone()));
                }
                if !entries.is_empty() {
                    changes.push(BaselineChange { clone_path: clone.path.clone(), entries });
                }
            }
        }
        // Vault writes too only while on and automatic: a read while the plugin is off never rewrites vaults.json (no baseline
        // stamp, no unlisted-clone housekeeping).
        let listing = listed_paths.filter(|_| only.is_none() && options.auto && store.writable());
        let housekeeping = match &listing {
            Some(listing) => self.listing_changes(&snapshot, listing)?,
            None => false,
        };
        let mut record = snapshot;
        if self.live() && (!changes.is_empty() || housekeeping) {
            if let Err(error) = self.set_baselines(workspace, repo_key, changes, listing).await {
                self.logger.warn(&format!("secret-files: could not record {workspace}/{repo_key}'s clone baselines ({})", error_text(&error)));
            }
            if let Some(now) = store.get(workspace, repo_key) {
                record = Rc::new(now);
            }
        }

        {
            let fresh = evaluated.into_iter().map(|(clone, evals)| (clone.path, evals));
            let mut kept = runtime.evals.borrow_mut();
            match kept.as_mut() {
                Some(kept) if only.is_some() => kept.extend(fresh),
                _ => *kept = Some(fresh.collect()),
            }
        }
        let detail = self.publish_if_changed(runtime, self.detail_of(runtime, &record));
        if self.live() {
            self.sync_watches(runtime, &record, only.as_deref()).await;
        }
        Ok(Some(detail))
    }

    // -- internals: wire mapping

    /// The vault as the wire has it, without its revision.
    fn detail_of(&self, runtime: &VaultRuntime, record: &VaultRecord) -> SecretVaultDetail {
        let runtime_clones = runtime.clones.borrow();
        let (known, evals) = (runtime.candidates.borrow(), runtime.evals.borrow());
        let mut candidates = IndexSet::new();
        for path in runtime_clones.iter().filter_map(|clone| known.get(&clone.path)).flatten() {
            if !record.files.iter().any(|file| &file.path == path) && !record.excluded.contains(path) {
                candidates.insert(path.clone());
            }
        }
        let mut candidates: Vec<String> = candidates.into_iter().collect();
        sort::sort(&mut candidates);
        let clones: Vec<SecretFilesClone> = runtime_clones
            .iter()
            .map(|clone| {
                let evals = evals.as_ref().and_then(|evals| evals.get(&clone.path));
                let evaluated = record.files.iter().filter_map(|file| evals?.get(&file.path));
                let files: Vec<SecretFileCloneState> = evaluated
                    .map(|evaluated| SecretFileCloneState {
                        path: evaluated.path.clone(),
                        state: evaluated.state,
                        refusal: evaluated.refusal,
                        content_token: evaluated.sha256.as_ref().map(|sha256| self.token_of(&clone.path, &evaluated.path, sha256)),
                    })
                    .collect();
                SecretFilesClone {
                    project_path: clone.path.clone(),
                    project_name: clone.name.clone(),
                    needs_attention: files.iter().any(|file| secret_file_needs_attention(file.state)),
                    files,
                }
            })
            .collect();
        let file = |file: &VaultFileRecord| {
            let current = file.versions.first()?;
            // Picked field by field: the stored record may carry more than the wire may see.
            let by = &current.updated_by;
            Some(SecretVaultFile {
                path: file.path.clone(),
                version: current.id.clone(),
                updated_at: current.updated_at.clone(),
                updated_by: SecretFileUpdatedBy {
                    kind: match by.kind {
                        SecretVaultUpdatedByKind::Agent => SecretFileUpdatedByKind::Agent,
                        SecretVaultUpdatedByKind::User => SecretFileUpdatedByKind::User,
                    },
                    thread_id: by.thread_id.clone(),
                    project_name: by.project_name.clone(),
                },
            })
        };
        SecretVaultDetail {
            workspace: record.workspace.clone(),
            repo_key: record.repo_key.clone(),
            file_count: record.files.len() as i64,
            clones_needing_attention: clones.iter().filter(|clone| clone.needs_attention).count() as i64,
            new_candidates: candidates.len() as i64,
            updated_at: record.updated_at.clone(),
            files: record.files.iter().filter_map(file).collect(),
            excluded: record.excluded.clone(),
            candidates,
            clones,
            revision: None,
        }
    }

    /// `detail` with its revision: when it differs from the last one published for this vault (or none was), it gets the next `seq`
    /// and goes out as an event; else it carries the last revision.
    fn publish_if_changed(&self, runtime: &VaultRuntime, detail: SecretVaultDetail) -> SecretVaultDetail {
        let serialized = json::stringify(&detail);
        let last = runtime.revision.borrow().clone();
        if let Some(revision) = last
            && runtime.last_published.borrow().as_ref() == Some(&serialized)
        {
            return SecretVaultDetail { revision: Some(revision), ..detail };
        }
        *runtime.last_published.borrow_mut() = Some(serialized);
        self.seq.set(self.seq.get() + 1);
        let revision = SecretVaultRevision { boot: self.boot.clone(), seq: self.seq.get() };
        *runtime.revision.borrow_mut() = Some(revision.clone());
        let detail = SecretVaultDetail { revision: Some(revision), ..detail };
        self.emit(SecretFilesChangedPayload::Changed { vault: detail.clone() });
        detail
    }

    fn emit(&self, payload: SecretFilesChangedPayload) {
        if let Err(error) = (self.options.publish)(payload) {
            self.logger.warn(&format!("secret-files: publishing a change failed ({})", error_text(&error)));
        }
    }

    // -- internals: runtimes, queues

    fn all_runtimes(&self) -> Vec<Rc<VaultRuntime>> {
        self.runtimes.borrow().values().cloned().collect()
    }

    fn runtime(&self, workspace: &str, repo_key: &str) -> Rc<VaultRuntime> {
        let fresh = || {
            Rc::new(VaultRuntime {
                workspace: workspace.into(),
                repo_key: repo_key.into(),
                queue: RefCell::new(Promise::resolved(())),
                clones: RefCell::default(),
                evals: RefCell::default(),
                tracked: RefCell::default(),
                tracked_failed_at: RefCell::default(),
                candidates: RefCell::default(),
                last_published: RefCell::default(),
                revision: RefCell::default(),
                watches: RefCell::default(),
                pending: Cell::new(0),
            })
        };
        self.runtimes.borrow_mut().entry(vault_key_of(workspace, repo_key)).or_insert_with(fresh).clone()
    }

    /// Reset a vault that no longer exists. Its runtime stays while operations are queued on it (so they still serialize) and is
    /// forgotten once idle ([`Self::release`]).
    fn drop_runtime(&self, runtime: &VaultRuntime, announce: bool) {
        self.close_watches(runtime);
        runtime.clones.borrow_mut().clear();
        *runtime.evals.borrow_mut() = None;
        runtime.tracked.borrow_mut().clear();
        runtime.tracked_failed_at.borrow_mut().clear();
        runtime.candidates.borrow_mut().clear();
        *runtime.last_published.borrow_mut() = None;
        *runtime.revision.borrow_mut() = None;
        if announce {
            self.emit(SecretFilesChangedPayload::Deleted { workspace: runtime.workspace.clone(), repo_key: runtime.repo_key.clone(), deleted: true });
        }
    }

    /// Forget an idle runtime whose vault doesn't exist (a read of an unknown vault, a failed setup, a deleted vault).
    fn release(&self, runtime: &Rc<VaultRuntime>) {
        if runtime.pending.get() > 0 {
            return;
        }
        let key = vault_key_of(&runtime.workspace, &runtime.repo_key);
        let known = self.runtimes.borrow().get(&key).is_some_and(|known| Rc::ptr_eq(known, runtime));
        if !known || self.options.store.get(&runtime.workspace, &runtime.repo_key).is_some() {
            return;
        }
        self.close_watches(runtime);
        self.runtimes.borrow_mut().shift_remove(&key);
    }

    /// Runs `task` once everything queued on the vault before it is over; never on the caller's stack. A failure doesn't break the
    /// chain.
    fn enqueue<T: Clone + 'static>(
        self: &Rc<Self>,
        runtime: &Rc<VaultRuntime>,
        task: impl Future<Output = rt::Result<T>> + 'static,
    ) -> Promise<rt::Result<T>> {
        runtime.pending.set(runtime.pending.get() + 1);
        let over = Deferred::new();
        let before = runtime.queue.replace(over.promise());
        let (service, runtime) = (self.clone(), runtime.clone());
        self.track(async move {
            tick().await;
            before.await;
            let result = task.await;
            over.resolve(());
            runtime.pending.set(runtime.pending.get() - 1);
            service.release(&runtime);
            result
        })
    }

    /// Queues a [`Self::refresh_vault`].
    fn enqueue_refresh(self: &Rc<Self>, runtime: &Rc<VaultRuntime>, options: RefreshOptions) -> Promise<rt::Result<()>> {
        let (service, target) = (self.clone(), runtime.clone());
        self.enqueue(runtime, async move { service.refresh_vault(&target, options).await.map(|_| ()) })
    }

    /// Starts `task` now; [`Self::idle`] waits for it.
    fn track<T: Clone + 'static>(self: &Rc<Self>, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let id = self.next_inflight.get();
        self.next_inflight.set(id + 1);
        let over = Deferred::new();
        self.inflight.borrow_mut().insert(id, over.promise());
        let service = self.clone();
        spawn(async move {
            let result = task.await;
            service.inflight.borrow_mut().shift_remove(&id);
            over.resolve(());
            result
        })
    }

    // -- internals: watchers (spec §5)

    /// Bring a vault's watches in line with its clones and files (`only`: that clone's alone). A watch whose directory is gone or was
    /// replaced (deleted and recreated: another inode, which the old watch never sees) is closed and, when the directory exists
    /// again, armed on the new one.
    async fn sync_watches(self: &Rc<Self>, runtime: &Rc<VaultRuntime>, record: &VaultRecord, only: Option<&str>) {
        // Relative dir → names that matter in it. The root also watches every path's first segment, so a parent directory that
        // appears is noticed.
        let mut wanted = IndexMap::<String, IndexSet<String>>::from([(String::new(), IndexSet::new())]);
        for file in &record.files {
            let dir = path::dirname(&file.path);
            let rel_dir = if dir == "." { String::new() } else { dir };
            wanted.entry(rel_dir).or_default().insert(path::basename(&file.path));
            let first = file.path.split('/').next().unwrap_or_default();
            wanted.entry(String::new()).or_default().insert(first.into());
        }
        let abs = |clone: &SecretFilesProject, rel_dir: &str| if rel_dir.is_empty() { clone.path.clone() } else { path::join(&[&clone.path, rel_dir]) };
        let targets: Vec<_> = runtime.clones.borrow().iter().filter(|clone| only.is_none_or(|only| clone.path == only)).cloned().collect();
        // The only awaits: every wanted directory's identity. The arming pass below is synchronous, after a last check that the
        // plugin is still on.
        let mut looks = Vec::new();
        for clone in &targets {
            for rel_dir in wanted.keys() {
                let dir = abs(clone, rel_dir);
                let identity = self.dir_identity.clone();
                looks.push(async move { (dir.clone(), identity(dir).await) });
            }
        }
        let identities: IndexMap<String, Option<String>> = all_settled(looks).await.into_iter().collect();
        if !self.live() {
            return;
        }
        if only.is_none() {
            let live: IndexSet<String> = runtime.clones.borrow().iter().map(|clone| clone.path.clone()).collect();
            let watches: Vec<_> = runtime.watches.borrow().iter().map(|(path, watch)| (path.clone(), watch.clone())).collect();
            for (clone_path, watch) in watches {
                if !live.contains(&clone_path) {
                    self.close_clone_watch(&watch);
                    runtime.watches.borrow_mut().shift_remove(&clone_path);
                }
            }
        }
        for clone in &targets {
            let watch = runtime.watches.borrow_mut().entry(clone.path.clone()).or_default().clone();
            let armed: Vec<_> = watch.dirs.borrow().iter().map(|(dir, watch)| (dir.clone(), watch.clone())).collect();
            for (rel_dir, dir_watch) in armed {
                if !wanted.contains_key(&rel_dir) {
                    dir_watch.close();
                    watch.dirs.borrow_mut().shift_remove(&rel_dir);
                }
            }
            for (rel_dir, names) in &wanted {
                let fresh = || Rc::new(DirWatch { handle: RefCell::default(), identity: RefCell::default(), names: RefCell::default() });
                let entry = watch.dirs.borrow_mut().entry(rel_dir.clone()).or_insert_with(fresh).clone();
                *entry.names.borrow_mut() = names.clone();
                let dir = abs(clone, rel_dir);
                let identity = identities.get(&dir).cloned().flatten();
                if entry.handle.borrow().is_some() {
                    if identity.is_some() && identity == *entry.identity.borrow() {
                        continue;
                    }
                    entry.close();
                }
                // Not there (now): the root watch (or the parent's) and the reconcile cover it.
                if identity.is_none() {
                    continue;
                }
                *entry.identity.borrow_mut() = identity;
                let failed = entry.clone();
                // Re-armed by the next check of this clone or the next reconcile.
                let on_error: SecretFilesWatchFailure = Rc::new(move |_| failed.close());
                // A missing directory (or no watches left): the root watch and the reconcile cover it.
                let handle = (self.watch_fn)(&dir, self.on_change(runtime, &clone.path, &entry, path::basename(&dir)), on_error).ok();
                *entry.handle.borrow_mut() = handle;
            }
        }
    }

    /// What a watch on the directory named `self_name` of a clone does with an event.
    fn on_change(self: &Rc<Self>, runtime: &Rc<VaultRuntime>, clone_path: &str, entry: &Rc<DirWatch>, self_name: String) -> SecretFilesWatchChange {
        let (service, runtime, clone_path, entry) = (Rc::downgrade(self), runtime.clone(), clone_path.to_string(), entry.clone());
        Rc::new(move |filename| {
            let Some(service) = service.upgrade() else { return };
            let name = filename.map(|filename| path::basename(&filename.replace('\\', "/")));
            if name.as_ref() == Some(&self_name) {
                // An event naming the watched directory itself: it was deleted, moved or replaced, and this watch is dead. The check
                // re-arms it on whatever directory is there then.
                entry.close();
                service.schedule_check(&runtime, &clone_path);
                return;
            }
            if name.is_some_and(|name| !entry.names.borrow().contains(&name)) {
                return;
            }
            service.schedule_check(&runtime, &clone_path);
        })
    }

    fn schedule_check(self: &Rc<Self>, runtime: &Rc<VaultRuntime>, clone_path: &str) {
        if !self.live() {
            return;
        }
        let watch = runtime.watches.borrow().get(clone_path).cloned();
        let Some(watch) = watch else { return };
        self.clear_check(&watch);
        let (service, runtime, clone_path, fired) = (Rc::downgrade(self), runtime.clone(), clone_path.to_string(), watch.clone());
        let check = Rc::new(move || {
            *fired.timer.borrow_mut() = None;
            let Some(service) = service.upgrade().filter(|service| service.live()) else { return };
            let refresh = service.enqueue_refresh(&runtime, RefreshOptions { only: Some(clone_path.clone()), auto: true, ..Default::default() });
            let runtime = runtime.clone();
            spawn(async move {
                if let Err(error) = refresh.await {
                    let (workspace, repo_key) = (&runtime.workspace, &runtime.repo_key);
                    service.logger.warn(&format!("secret-files: checking a clone of {workspace}/{repo_key} failed ({})", error_text(&error)));
                }
            })
            .detach();
        });
        let timer = self.timers.set_timeout(check, self.debounce_ms);
        *watch.timer.borrow_mut() = Some(timer);
    }

    fn clear_check(&self, watch: &CloneWatch) {
        let timer = watch.timer.borrow_mut().take();
        if let Some(timer) = timer {
            self.timers.clear_timeout(&timer);
        }
    }

    fn close_clone_watch(&self, watch: &CloneWatch) {
        self.clear_check(watch);
        let dirs = watch.dirs.take();
        for dir_watch in dirs.values() {
            dir_watch.close();
        }
    }

    fn close_watches(&self, runtime: &VaultRuntime) {
        let watches = runtime.watches.take();
        for watch in watches.values() {
            self.close_clone_watch(watch);
        }
    }
}

// Helpers

fn too_many_files() -> rt::Error {
    refusal(SecretFilesErrorCode::TooManyFiles, format!("A vault manages at most {SECRET_FILES_MAX_PER_VAULT} files."))
}

fn require_managed<'a>(record: &VaultRecord, paths: impl IntoIterator<Item = &'a String>) -> rt::Result<()> {
    match paths.into_iter().find(|path| !record.files.iter().any(|file| &file.path == *path)) {
        Some(path) => Err(not_managed(path)),
        None => Ok(()),
    }
}

/// The record's files `selection` names (already known to be managed), in its order; every file without one.
fn wanted_files<'a>(record: &'a VaultRecord, selection: Option<&IndexSet<String>>) -> Vec<&'a VaultFileRecord> {
    match selection {
        Some(selection) => selection.iter().filter_map(|path| record.files.iter().find(|file| &file.path == path)).collect(),
        None => record.files.iter().collect(),
    }
}

/// CONTENT_CHANGED (nothing written) unless every expected file still has the token the caller saw.
fn require_expected(
    clone: &SecretFilesProject,
    expect: &IndexMap<String, Option<String>>,
    tokens: &IndexMap<String, Option<Option<String>>>,
) -> rt::Result<()> {
    for (path, token) in expect {
        if tokens.get(path).and_then(Option::as_ref) != Some(token) {
            return Err(refusal(
                SecretFilesErrorCode::ContentChanged,
                format!("{path} changed in {} since it was shown; nothing was written.", clone.name),
            ));
        }
    }
    Ok(())
}

/// `retired` with `files` retired too: each goes to the front, merged with an earlier retirement of its path (newest versions first,
/// at most `SECRET_FILE_HISTORY_MAX`), at most `SECRET_FILES_MAX_PER_VAULT` retired files (the oldest retirements drop off).
fn retire(retired: Vec<VaultFileRecord>, files: Vec<VaultFileRecord>) -> Vec<VaultFileRecord> {
    let mut out = retired;
    for file in files {
        let earlier = out.iter().find(|candidate| candidate.path == file.path);
        let (mut versions, mut extra) = (file.versions, Map::new());
        if let Some(earlier) = earlier {
            let ids: IndexSet<String> = versions.iter().map(|version| version.id.clone()).collect();
            versions.extend(earlier.versions.iter().filter(|version| !ids.contains(&version.id)).cloned());
            extra = earlier.extra.clone();
        }
        versions.truncate(SECRET_FILE_HISTORY_MAX);
        extra.extend(file.extra);
        out.retain(|candidate| candidate.path != file.path);
        out.insert(0, VaultFileRecord { path: file.path, versions, extra });
    }
    out.truncate(SECRET_FILES_MAX_PER_VAULT);
    out
}

/// The vault's clones: non-archived projects of that workspace with that repo key, by name.
fn clones_of(projects: &[SecretFilesProject], workspace: &str, repo_key: &str) -> Vec<SecretFilesProject> {
    let is_clone = |project: &&SecretFilesProject| {
        project.workspace == workspace && project.repo_key.as_deref() == Some(repo_key) && project.is_archived != Some(true)
    };
    let mut clones: Vec<_> = projects.iter().filter(is_clone).cloned().collect();
    sort::sort_by(&mut clones, |a, b| intl::locale_compare(&a.name, &b.name).then_with(|| intl::locale_compare(&a.path, &b.path)));
    clones
}

/// Lines end at `\n` (or `\r\n`); what follows the last one counts when there is any.
fn line_count_of(content: &[u8]) -> i64 {
    let ends = content.iter().filter(|byte| **byte == b'\n').count() as i64;
    ends + i64::from(content.last().is_some_and(|last| *last != b'\n'))
}

/// Per key, per variant: a small class number shared by variants with an equal value (`None`: no such key).
fn value_classes(variants: &[SecretFileVariant], parsed: &[IndexMap<String, String>]) -> Vec<SecretFileCandidateKey> {
    let order: IndexSet<&String> = parsed.iter().flat_map(IndexMap::keys).collect();
    let classes_of = |key: &String| {
        let mut classes = IndexMap::<&String, i64>::new();
        let mut by_variant = IndexMap::new();
        for (variant, env) in variants.iter().zip(parsed) {
            let class = env.get(key).map(|value| {
                let next = classes.len() as i64;
                *classes.entry(value).or_insert(next)
            });
            by_variant.insert(variant.variant_id.clone(), class);
        }
        SecretFileCandidateKey { key: key.clone(), by_variant }
    };
    order.into_iter().map(classes_of).collect()
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;

#[cfg(test)]
#[path = "service_integration_test.rs"]
mod service_integration_test;
