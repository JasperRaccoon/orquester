//! Port of apps/daemon/src/boxes/sync/config-sync.ts
//!
//! `BoxConfigSync` (spec §8.3): keeps every box's copy of the agent config it runs with equal to
//! the host's, and turns changes made inside a box into change sets the owner approves or denies.
//!
//! **State per (box, host path).** The baseline (`store.rs`) holds the view hash both sides last
//! agreed on and the box file's size and mtime then. With H = the host's view hash now, B = the
//! box's, K = the baseline (null = absent on that side):
//!
//! | situation | action |
//! |---|---|
//! | H = B | in sync; K := H |
//! | in a pending set, host unchanged since it was made | held: the box keeps its version |
//! | in a pending set, host changed | the set goes `stale`, the host copy is pushed (host wins) |
//! | account root, H = K (or no K and no host file) | box-made change: collected for approval |
//! | anything else | host wins: push the host copy, or delete the box file |
//!
//! Prepared Agent Profile dirs are host → box only (their versions are immutable on the host), so
//! every difference there is "anything else".
//!
//! **When it runs.** `ensure_synced` = a full pass (host walk, box walk, hashes) for the scope;
//! `watch` = host `fs.watch` → a host-only pass within ~`host_debounce_ms` (pushes, deletes), box
//! `fs.watch` → a pass over the reported paths, and a full pass on every reconnect; `turn_ended` =
//! a full pass over the box's account roots, then everything collected becomes ONE change set for
//! that thread. Box changes made while no turn runs (no `turn_started` pending) are grouped after
//! `idle_flush_ms` of quiet with `thread_id: None`. Every operation on one box runs in that box's
//! queue, so passes, decisions and flushes never interleave.
//!
//! **Decisions** (`decide`): approve writes the box's version to the host (through symlinks to their
//! targets; MCP secrets restored by the codec) and then pushes it to every other box; deny puts the
//! host's version back in the box (or deletes a file the box added). A set whose host copy moved
//! since it was made is marked `stale` instead and the host copy wins; a file whose box copy moved
//! since (a newer change, in a newer set) is left out of the decision.
//!
//! **Sending.** A pass with at least `bulk_min_files` raw files to send (a new box's first sync, a
//! plugin update) sends them as ONE gzipped tar stream extracted in the box (`tar-write`), then
//! reads the box's size and mtime of each with one concurrent listing of their dirs for the
//! baseline. `tar` keeps each file's mode bits (the box user's umask applies, as for any `tar -x`
//! by a non-root user: exec bits survive, group/other write may not) and its whole-second mtime.
//! If the box's `orq-agent` cannot inflate (older than `compression`) the stream goes plain; if
//! `tar-write` fails at all, the files go one by one. Codec'd configs, small batches and that
//! fallback use a file channel per file, `PUSH_CONCURRENCY` at a time.
//!
//! **Shared dirs: mirrored links.** `sync_account_home` makes `skills`, `plugins` (and `commands`)
//! of every Claude account home links to ONE shared dir. On a POSIX box with identity paths, an
//! included top-level entry of an account root that is a link to a dir named like the entry
//! (`<home>/skills` → `…/.claude/skills`) becomes the same link in the box, and its target is
//! synced ONCE per box as a *linked root*: root = the target's parent, the account rule with only
//! that entry included, two-way like the account root. Its box paths are the target's (the box
//! uses the host's paths), so its baselines, change sets and approvals name the shared files
//! themselves: a box-made change under it is one change, approved once, written to the host file
//! it names (deny list checked on its realpath, as always), and pushed to every other box. The
//! account root then neither walks nor accepts anything below a mirrored entry. Not mirrored (the
//! link's target walked and materialized as before): Windows boxes (links need privileges there)
//! and mapped paths, prepared profile dirs, a target named otherwise, inside the root or holding
//! it, a denied target (never synced at all), and every box where making a link failed once.
//! When the host's entry stops being such a link the box link is removed and the entry syncs as
//! a real dir; when a real dir becomes one, the box's old copy moves to the target (if the box has
//! none yet; else it is dropped) with its baselines, and pending sets touching it go stale.
//!
//! **Claude's plugin cache.** Below `plugins/cache` only the dirs some `installed_plugins.json`
//! points at sync (the host's, and the box's so that a plugin installed in the box is collected
//! for approval with its files); old versions and `temp_git_*` clones stay out.
use super::box_fs::{BoxHasher, exec_box_hasher};
use super::host_fs::{HostFile, HostViewHashes, HostWatchTarget};
use super::rules::{SyncAgent, SyncRule, default_sync_deny_roots};
use super::store::{BoxConfigChangeStore, BoxSyncBaselines};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxConfigChangeDecision, BoxConfigChangeSet, BoxConfigChangesResponse};
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxConnection, BoxEnsureSyncedOptions, BoxHub, BoxSyncProgress, BoxSyncScope};
use orq_config_3::config_pkg::{StoredBoxConfigChangeSet, session_profile_prepared_root_dir};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::events::Subscription;
use rt::fs::FsWatcher;
use rt::promise::Promise;
use rt::stream::Bytes;
use rt::time::Timer;
use rt::{ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// TS's `{ info?, warn? }`: a method left out does nothing.
pub use rt::console::Logger as BoxSyncLogger;

/// What a [`BoxConfigSyncService`] is made with.
#[derive(Clone)]
pub struct BoxConfigSyncOptions {
    pub appdir: String,
    /// Only `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// Broadcast hook for `BOX_CONFIG_CHANGES_EVENT` (wired to the daemon broadcaster).
    pub publish: Option<Rc<dyn Fn(&BoxConfigChangesResponse)>>,
    /// Only `info` and `warn` are used.
    pub logger: Option<Rc<dyn BoxSyncLogger>>,
    /// Agent Profiles prepared root; roots inside it are host → box only. Default from `appdir`; `Some(None)`: there is none.
    pub prepared_root: Option<Option<String>>,
    /// Realpath roots never read nor written. Default: the daemon's keys, secret stores, box dir, profile sources.
    pub deny_roots: Option<Vec<String>>,
    /// Host change → box push delay (coalesces bursts). Default 250.
    pub host_debounce_ms: Option<i64>,
    /// Quiet time before box changes made outside a turn become a change set. Default 3000.
    pub idle_flush_ms: Option<i64>,
    /// How long a `turn_started` mark holds the idle flush without its `turn_ended` (default 6 h): a turn whose end never arrives (the agent
    /// host gone mid-turn) must not hold a box's changes back for good. Past it, the changes are grouped by the idle debounce again.
    pub turn_mark_max_ms: Option<i64>,
    /// Box event coalescing delay. Default 100.
    pub box_event_debounce_ms: Option<i64>,
    /// Default [`exec_box_hasher`].
    pub hasher: Option<BoxHasher>,
    /// Watch host trees with `fs.watch` (`Some(false)`: call [`BoxConfigSyncService::host_changed`] instead).
    pub watch_host: Option<bool>,
    /// A pass sending at least this many raw files sends them as one tar stream (default [`BULK_MIN_FILES`]).
    pub bulk_min_files: Option<usize>,
    pub now: Option<Rc<dyn Fn() -> Date>>,
}
impl BoxConfigSyncOptions {
    /// The required ones; everything else at its default.
    pub fn new(appdir: impl Into<String>, hub: Rc<dyn BoxHub>) -> Self {
        Self {
            appdir: appdir.into(),
            hub,
            publish: None,
            logger: None,
            prepared_root: None,
            deny_roots: None,
            host_debounce_ms: None,
            idle_flush_ms: None,
            turn_mark_max_ms: None,
            box_event_debounce_ms: None,
            hasher: None,
            watch_host: None,
            bulk_min_files: None,
            now: None,
        }
    }
}

/// Raw files a pass sends as one tar stream from this many on.
pub const BULK_MIN_FILES: usize = 16;
/// File channels (or removals, mkdirs) in flight at once when files go one by one.
const PUSH_CONCURRENCY: usize = 12;

/// A refusal of the sync; `status` is the HTTP one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxSyncError {
    pub code: String,
    pub message: String,
    pub status: i64,
}
impl BoxSyncError {
    /// `new BoxSyncError(code, message, status)`.
    pub fn new(code: impl Into<String>, message: impl Into<String>, status: i64) -> Self {
        Self { code: code.into(), message: message.into(), status }
    }
}
impl ErrorClass for BoxSyncError {
    fn name(&self) -> Cow<'static, str> {
        "BoxSyncError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// One config root of a scope, with its rules.
struct SyncRoot {
    key: String,
    root: String,
    agent: SyncAgent,
    rule: SyncRule,
    /// A linked root (module doc): the one top-level entry it stands for.
    link: Option<String>,
}

/// The mode of a pass.
#[derive(Clone)]
enum PassMode {
    Full,
    Host,
    Paths(IndexSet<String>),
}

#[derive(Clone)]
struct PassOptions {
    mode: PassMode,
    signal: Option<AbortSignal>,
    on_progress: Option<Rc<dyn Fn(BoxSyncProgress)>>,
}

type HostMatcher = Rc<dyn Fn(Option<&str>) -> bool>;

struct HostWatcherEntry {
    watcher: FsWatcher,
    matchers: RefCell<Vec<HostMatcher>>,
}

struct WatchedScope {
    roots: Vec<Rc<SyncRoot>>,
    refs: Cell<usize>,
}

#[derive(Clone)]
struct BoxWatch {
    root: Rc<SyncRoot>,
    dir: String,
}

struct LinkedRoot {
    root: Rc<SyncRoot>,
    owners: RefCell<IndexSet<String>>,
}

/// The state of one box. No `RefCell` borrow outlives a statement that can re-enter or await.
struct Runtime {
    box_id: String,
    /// Watched scopes by key, ref-counted.
    scopes: RefCell<IndexMap<String, Rc<WatchedScope>>>,
    /// Every root synced for this box (by `ensure_synced` or `watch`).
    roots: RefCell<IndexMap<String, Rc<SyncRoot>>>,
    /// Box-made changes waiting to become a change set: host path → root.
    collected: RefCell<IndexMap<String, Rc<SyncRoot>>>,
    /// Threads with a turn running in this box → when it was marked (ms).
    running: RefCell<IndexMap<String, i64>>,
    /// The tail of the box's queue, failed operations included.
    chain: RefCell<Promise<()>>,
    flush_timer: RefCell<Option<Timer>>,
    host_timer: RefCell<Option<Timer>>,
    box_event_timer: RefCell<Option<Timer>>,
    box_event_paths: RefCell<IndexMap<String, IndexSet<String>>>,
    host_targets: RefCell<IndexMap<String, Vec<HostWatchTarget>>>,
    /// Root key → the host dirs its last host walk saw (a dir new since then gets a second look).
    host_dirs: RefCell<IndexMap<String, IndexSet<String>>>,
    host_watchers: RefCell<IndexMap<String, Rc<HostWatcherEntry>>>,
    /// Box `fs.watch` ids → the root and dir they cover.
    box_watches: RefCell<IndexMap<String, BoxWatch>>,
    connection: RefCell<Option<Rc<dyn BoxConnection>>>,
    unbind: RefCell<Vec<Subscription>>,
    hub_unsub: RefCell<Option<Subscription>>,
    /// Linked roots by key, with the keys of the roots whose link they stand for.
    linked: RefCell<IndexMap<String, Rc<LinkedRoot>>>,
    /// Root key → its mirrored top-level entries (name → target realpath), as of its last host walk.
    links_of: RefCell<IndexMap<String, IndexMap<String, String>>>,
    /// Box top-level entries known (this connection) to be in the shape the host wants: path → `dir` or `link:<target>`.
    box_tops: RefCell<IndexMap<String, String>>,
    /// Making a link in this box failed: nothing is mirrored here any more.
    no_links: Cell<bool>,
    /// `tar-write` failed on this connection: files go one by one until it reconnects.
    no_tar: Cell<bool>,
    /// `orq-agent` here did not inflate a gzipped tar: plain ones until it reconnects.
    no_gzip: Cell<bool>,
    /// Root key → the plugin cache dirs the box's `installed_plugins.json` named at its last read.
    box_plugin_dirs: RefCell<IndexMap<String, IndexSet<String>>>,
}

/// Both sides of one path, as a change set file sees them.
struct Observed {
    rel: String,
    host_file: Option<HostFile>,
    host_bytes: Option<Bytes>,
    host_view: Option<Bytes>,
    hh: Option<String>,
    box_mode: Option<i64>,
    box_size: i64,
    box_mtime_ms: f64,
    box_bytes: Option<Bytes>,
    box_view: Option<Bytes>,
    bh: Option<String>,
    /// A raw box file too large to read for a diff (its hash came from the box).
    too_large: bool,
    /// The host file is a config that does not parse: never synced, never overwritten.
    unsyncable: bool,
}

/// Text diffs are computed for files up to this size; larger ones say so instead.
const DIFF_READ_MAX_BYTES: i64 = 1024 * 1024;

const WATCH_IGNORE: [&str; 3] = [".git", "node_modules", "__pycache__"];

/// The wire shape of a stored set (internal pins stripped); `None` for a state this build does not know.
pub fn wire_change_set(set: &StoredBoxConfigChangeSet) -> Option<BoxConfigChangeSet> {
    todo!()
}

/// The config sync of every box (module doc). Its [`BoxConfigSync`] methods are the trait's.
pub struct BoxConfigSyncService {
    options: BoxConfigSyncOptions,
    /// Callbacks and queued operations hold the service through this.
    this: Weak<Self>,
    runtimes: RefCell<IndexMap<String, Rc<Runtime>>>,
    store: Rc<BoxConfigChangeStore>,
    baselines: Rc<BoxSyncBaselines>,
    hashes: HostViewHashes,
    hasher: BoxHasher,
    prepared_root: Option<String>,
    /// Connections whose box got the managed hook script (a `WeakSet`).
    hook_scripts: RefCell<Vec<Weak<dyn BoxConnection>>>,
    deny_roots: Vec<String>,
    host_debounce_ms: i64,
    idle_flush_ms: i64,
    turn_mark_max_ms: i64,
    box_event_debounce_ms: i64,
    bulk_min_files: usize,
    now: Rc<dyn Fn() -> Date>,
    watch_counter: Cell<u64>,
    closed: Cell<bool>,
}
impl BoxConfigSyncService {
    /// Starts nothing: a box is touched by its first call.
    pub fn new(options: BoxConfigSyncOptions) -> Rc<Self> {
        let now = options.now.clone().unwrap_or_else(|| Rc::new(Date::now));
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            runtimes: RefCell::default(),
            store: BoxConfigChangeStore::new(&options.appdir, Some(now.clone())),
            baselines: BoxSyncBaselines::new(&options.appdir),
            hashes: HostViewHashes::new(),
            hasher: options.hasher.clone().unwrap_or_else(|| Rc::new(exec_box_hasher)),
            prepared_root: options.prepared_root.clone().unwrap_or_else(|| Some(session_profile_prepared_root_dir(&options.appdir))),
            hook_scripts: RefCell::default(),
            deny_roots: options.deny_roots.clone().unwrap_or_else(|| default_sync_deny_roots(&options.appdir)),
            host_debounce_ms: options.host_debounce_ms.unwrap_or(250),
            idle_flush_ms: options.idle_flush_ms.unwrap_or(3000),
            turn_mark_max_ms: options.turn_mark_max_ms.unwrap_or(6 * 60 * 60_000),
            box_event_debounce_ms: options.box_event_debounce_ms.unwrap_or(100),
            bulk_min_files: options.bulk_min_files.unwrap_or(BULK_MIN_FILES),
            now,
            watch_counter: Cell::new(0),
            closed: Cell::new(false),
            options,
        })
    }

    // Change sets (routes)

    /// Every change set, pending first, newest first within a state.
    pub async fn list_changes(&self) -> Result<Vec<BoxConfigChangeSet>> {
        todo!()
    }
    /// Approve or deny a pending set. Fails with a [`BoxSyncError`] (404 / 409) when it cannot be decided. A set whose host copy moved since is
    /// not a failure: it comes back `stale`.
    pub async fn decide(&self, id: &str, decision: BoxConfigChangeDecision) -> Result<BoxConfigChangeSet> {
        todo!()
    }
    /// Forget a destroyed box: stop its watches, drop its baseline, mark its pending sets stale.
    pub async fn forget_box(&self, box_id: &str) -> Result<()> {
        todo!()
    }
    /// A host file under a box's watched roots changed: push now (what the host watchers trigger, debounced).
    pub async fn host_changed(&self, box_id: &str) -> Result<()> {
        todo!()
    }
    /// Wait for every queued operation of a box, or of every box (tests, shutdown), and persist the baselines.
    pub async fn idle(&self, box_id: Option<&str>) -> Result<()> {
        todo!()
    }
    /// Stop every watcher and timer; persist baselines.
    pub async fn close(&self) -> Result<()> {
        todo!()
    }
}
#[async_trait(?Send)]
impl BoxConfigSync for BoxConfigSyncService {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: AbortSignal, options: BoxEnsureSyncedOptions) -> Result<()> {
        todo!()
    }
    fn watch(&self, box_id: &str, scope: &BoxSyncScope) -> Result<Subscription> {
        todo!()
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str) -> Result<()> {
        todo!()
    }
    fn turn_started(&self, box_id: &str, thread_id: &str) -> Result<()> {
        todo!()
    }
}
