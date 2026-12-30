//! Port of apps/daemon/src/boxes/sync/config-sync.ts
//!
//! `BoxConfigSync`: keeps every box's copy of the agent config it runs with equal to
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
//! since (a newer change, in a newer set) is left out of the decision. An approved file that could
//! not be written to the host fails the decision and the set stays pending.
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
use super::box_fs::{
    BoxFile, BoxHashItem, BoxHasher, BoxTarFile, ReadBoxFileOptions, WriteBoxTarOptions, box_path_of, box_stat, exec_box_hasher, for_each_limited, is_closed_error,
    read_box_file, remove_box_path, stat_box_files, walk_box, write_box_file, write_box_tar,
};
use super::codecs::{CodecContext, sync_codec};
use super::host_fs::{
    HostFile, HostViewHashes, HostWalkOptions, HostWatchTarget, HostWriteOptions, MAX_SYNC_FILE_BYTES, MirrorLink, host_file_at, host_write_target,
    is_absent_error, or_absent, rel_of, sha256, walk_host, write_host_file_atomic, write_host_stream_atomic,
};
use super::rules::{
    CLAUDE_INSTALLED_PLUGINS_REL, ExecutableChangeInput, SyncAgent, SyncCodecId, SyncRootKind, SyncRule, default_sync_deny_roots, executable_config_keys,
    installed_plugin_cache_dirs, is_denied_real_path, is_executable_change, is_inside_path, is_synced_rel, is_uninstalled_plugin_cache, rule_excluding,
    rule_with_only, sync_root_kind, sync_rule_for,
};
use super::store::{BoxConfigChangeStore, BoxSyncBaselines, SharedBaselines, SharedChangeSet};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BOX_CONFIG_DIFF_MAX_CHARS, BoxAgentEnsurePathsParams, BoxConfigChangeDecision, BoxConfigChangeFile, BoxConfigChangeKind, BoxConfigChangeSet,
    BoxConfigChangeState, BoxConfigChangesResponse, BoxFsKind, BoxFsMkdirParams, BoxFsRenameParams, BoxFsStatParams, BoxFsSymlinkParams, BoxFsUnwatchParams,
    BoxFsWatchParams, BoxOs, BoxPathMap, BoxPathParams, box_methods, box_to_host_path,
};
use orq_boxes_1::boxes::contracts::{
    BoxConfigSync, BoxConnection, BoxConnectionExt, BoxEnsureSyncedOptions, BoxHub, BoxReadFileOptions, BoxRequestOptions, BoxSyncProgress, BoxSyncScope,
    BoxWriteFileOptions,
};
use orq_config_3::config_pkg::{
    BoxSyncBaselineEntry, StoredBoxConfigChangeFile, StoredBoxConfigChangeSet, daemon_config_dir, session_profile_prepared_root_dir,
};
use orq_mcp_tools_1::mcp::tools::agent_profile_preview::unified_diff;
use orq_root_1::agent_hooks::{agent_hook_script, agent_hook_script_path};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::events::Subscription;
use rt::fs::{FsWatcher, MkdirOptions, ReadStreamOptions, RmOptions, WatchOptions, create_read_stream, watch as watch_fs};
use rt::path;
use rt::promise::{Promise, enqueue_on};
use rt::stream::Bytes;
use rt::time::{Timer, set_timeout};
use rt::{Error, ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

/// TS's `{ warn? }`: a method left out does nothing.
pub use rt::console::Logger as BoxSyncLogger;

/// What a [`BoxConfigSyncService`] is made with.
#[derive(Clone)]
pub struct BoxConfigSyncOptions {
    pub appdir: String,
    /// Only `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// Broadcast hook for `BOX_CONFIG_CHANGES_EVENT` (wired to the daemon broadcaster).
    pub publish: Option<Rc<dyn Fn(&BoxConfigChangesResponse)>>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn BoxSyncLogger>>,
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

fn linked_root_key(agent: SyncAgent, target: &str) -> String {
    format!("{agent}:link:{target}")
}

type Connection = Rc<dyn BoxConnection>;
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
    host_dirs: RefCell<IndexMap<String, Rc<IndexSet<String>>>>,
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

fn looks_binary(data: &[u8]) -> bool {
    data.iter().take(8000).any(|byte| *byte == 0) || std::str::from_utf8(data).is_err()
}

/// The first segment of a relative path.
fn top_of(rel: &str) -> &str {
    rel.split('/').next().unwrap_or_default()
}

/// A request that `signal` (if any) aborts.
fn aborting(signal: Option<&AbortSignal>) -> BoxRequestOptions {
    BoxRequestOptions { signal: signal.cloned(), ..Default::default() }
}

fn throw_if_aborted(signal: Option<&AbortSignal>) -> Result<()> {
    signal.map_or(Ok(()), AbortSignal::throw_if_aborted)
}

fn baseline_entry(h: &str, s: i64, m: f64) -> BoxSyncBaselineEntry {
    BoxSyncBaselineEntry { h: h.to_owned(), s: s as f64, m, ..Default::default() }
}

/// Every dir above `path` that is still below `root`, the nearest first.
fn dirs_above(root: &str, path: &str) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut dir = path::dirname(path);
    while rel_of(root, &dir).is_some() {
        let next = path::dirname(&dir);
        dirs.push(std::mem::replace(&mut dir, next));
    }
    dirs
}

/// Whether `path` (below `root`) is one of `unreadable` or below one.
fn is_unreadable(unreadable: &IndexSet<String>, root: &str, path: &str) -> bool {
    unreadable.contains(path) || unreadable.contains(root) || dirs_above(root, path).iter().any(|dir| unreadable.contains(dir))
}

fn to_wire_state(state: &str) -> Option<BoxConfigChangeState> {
    match state {
        "pending" => Some(BoxConfigChangeState::Pending),
        "approved" => Some(BoxConfigChangeState::Approved),
        "denied" => Some(BoxConfigChangeState::Denied),
        "stale" => Some(BoxConfigChangeState::Stale),
        _ => None,
    }
}

/// The wire shape of a stored set (internal pins stripped); `None` for a state this build does not know.
pub fn wire_change_set(set: &StoredBoxConfigChangeSet) -> Option<BoxConfigChangeSet> {
    let state = to_wire_state(&set.state)?;
    Some(BoxConfigChangeSet {
        id: set.id.clone(),
        box_id: set.box_id.clone(),
        thread_id: set.thread_id.clone().flatten(),
        created_at: set.created_at.clone(),
        decided_at: set.decided_at.clone().flatten(),
        state,
        files: set
            .files
            .iter()
            .map(|file| BoxConfigChangeFile {
                path: file.path.clone(),
                change: match file.change.as_str() {
                    "added" => BoxConfigChangeKind::Added,
                    "deleted" => BoxConfigChangeKind::Deleted,
                    _ => BoxConfigChangeKind::Modified,
                },
                executable: file.executable.unwrap_or(false),
                diff: file.diff.clone().unwrap_or_default(),
                truncated: file.truncated.unwrap_or(false),
                binary: file.binary.unwrap_or(false),
                diff_omitted: None,
            })
            .collect(),
        files_omitted: None,
    })
}

/// A decided set stays listed this long: an app that was away shows how a card it had open ended.
const LISTED_DECIDED_MS: i64 = 24 * 60 * 60 * 1000;
/// In a left-out diff's place: an app from before `diffOmitted` shows it as the diff, never as "nothing changed".
const OMITTED_DIFF_TEXT: &str = "(Not loaded: update or reload Orquester to read this diff.)";

/// A set as the list, the event and a decision's answer carry it (`BoxConfigChangesResponse`).
fn change_set_row(mut set: BoxConfigChangeSet) -> BoxConfigChangeSet {
    if set.state != BoxConfigChangeState::Pending {
        return BoxConfigChangeSet { files: Vec::new(), files_omitted: Some(true), ..set };
    }
    for file in set.files.iter_mut().filter(|file| !file.diff.is_empty()) {
        file.diff = OMITTED_DIFF_TEXT.to_owned();
        file.diff_omitted = Some(true);
    }
    set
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
    /// Agent Profiles prepared root; roots inside it are host → box only.
    prepared_root: String,
    /// Connections whose box got the managed hook script (a `WeakSet`).
    hook_scripts: RefCell<Vec<Weak<dyn BoxConnection>>>,
    /// Realpath roots never read nor written: the daemon's keys, secret stores, box dir, profile sources.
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
            hashes: HostViewHashes::default(),
            hasher: options.hasher.clone().unwrap_or_else(|| Rc::new(exec_box_hasher)),
            prepared_root: session_profile_prepared_root_dir(&options.appdir),
            hook_scripts: RefCell::default(),
            deny_roots: default_sync_deny_roots(&options.appdir),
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

    /// The service itself, for what outlives the call.
    fn me(&self) -> Rc<Self> {
        self.this.upgrade().expect("the service is held by its caller")
    }
    fn warn(&self, line: impl AsRef<str>) {
        if let Some(logger) = &self.options.logger {
            logger.warn(line.as_ref());
        }
    }
    fn now_ms(&self) -> i64 {
        (self.now)().get_time() as i64
    }
    fn now_iso(&self) -> Result<String> {
        (self.now)().to_iso_string()
    }

    /// The managed hook script at its host path in the box, once per connection: the synced configs' managed hooks (Codex `hooks.json`,
    /// Claude and Grok settings) run it by that path, and every run of a missing one is a failed hook in the chat. It exits 0 there (no
    /// daemon socket to post to). Best effort: a failure is logged, never the sync's.
    async fn ensure_hook_script(&self, connection: &Connection) -> Result<()> {
        let is_this = |known: &Weak<dyn BoxConnection>| known.upgrade().is_some_and(|known| std::ptr::addr_eq(Rc::as_ptr(&known), Rc::as_ptr(connection)));
        if connection.sys().os == BoxOs::Win32 || self.hook_scripts.borrow().iter().any(is_this) {
            return Ok(());
        }
        let path = box_path_of(&**connection, &agent_hook_script_path(&daemon_config_dir(&self.options.appdir)))?;
        let options = BoxWriteFileOptions { mode: Some(0o755), mkdirs: Some(true) };
        match connection.write_file(&path, agent_hook_script().into(), options).await {
            Ok(()) => {
                let mut known = self.hook_scripts.borrow_mut();
                known.retain(|connection| connection.strong_count() > 0);
                known.push(Rc::downgrade(connection));
            }
            Err(error) => self.warn(format!("box sync ({}): could not write the agent hook script: {}", connection.box_id(), error.message())),
        }
        Ok(())
    }

    // Change sets (routes)

    /// Every change set, pending first, newest first within a state.
    pub async fn list_changes(&self) -> Result<Vec<BoxConfigChangeSet>> {
        self.store.load().await?;
        let cutoff = (self.now)().get_time() - LISTED_DECIDED_MS as f64;
        let listed = |set: &StoredBoxConfigChangeSet| {
            let decided_at = set.decided_at.as_ref().and_then(Option::as_ref).unwrap_or(&set.created_at);
            set.state == "pending" || rt::date::parse(decided_at) >= cutoff
        };
        let sets = self.store.list();
        let sets = sets.iter().map(|set| set.borrow()).filter(|set| listed(set));
        let mut changes: Vec<BoxConfigChangeSet> = sets.filter_map(|set| wire_change_set(&set)).map(change_set_row).collect();
        rt::sort::sort_by_num(&mut changes, |a, b| {
            let a_pending = a.state == BoxConfigChangeState::Pending;
            if a_pending != (b.state == BoxConfigChangeState::Pending) {
                return if a_pending { -1.0 } else { 1.0 };
            }
            rt::date::parse(&b.created_at) - rt::date::parse(&a.created_at)
        });
        Ok(changes)
    }
    /// One change set with every file and diff. Fails with a [`BoxSyncError`] (404) when there is none.
    pub async fn get_change(&self, id: &str) -> Result<BoxConfigChangeSet> {
        self.store.load().await?;
        let wire = self.store.get(id).and_then(|set| wire_change_set(&set.borrow()));
        wire.ok_or_else(|| BoxSyncError::new("BOX_CONFIG_CHANGE_NOT_FOUND", "No such box config change.", 404).into())
    }
    /// Approve or deny a pending set; answers its row. Fails with a [`BoxSyncError`] (404 / 409, or 500 when a copy could not be read or the host write failed)
    /// when it cannot be decided. A set whose host copy moved since is not a failure: it comes back `stale`.
    pub async fn decide(&self, id: &str, decision: BoxConfigChangeDecision) -> Result<BoxConfigChangeSet> {
        self.store.load().await?;
        let found = self.store.get(id).ok_or_else(|| BoxSyncError::new("BOX_CONFIG_CHANGE_NOT_FOUND", "No such box config change.", 404))?;
        let (state, box_id) = {
            let found = found.borrow();
            (found.state.clone(), found.box_id.clone())
        };
        if state != "pending" {
            return Err(BoxSyncError::new("BOX_CONFIG_CHANGE_DECIDED", format!("This change was already {state}."), 409).into());
        }
        let Some(connection) = self.options.hub.get(&box_id).filter(|connection| connection.connected()) else {
            return Err(BoxSyncError::new("BOX_NOT_READY", "The box is not connected; its change can be decided once it is back.", 409).into());
        };
        let runtime = self.runtime(&box_id);
        let (me, queued, id) = (self.me(), runtime.clone(), id.to_owned());
        let decided = self.enqueue(&runtime, async move { me.decide_now(&queued, &connection, &id, decision).await }).await?;
        let wire = wire_change_set(&decided.borrow());
        wire.map(change_set_row).ok_or_else(|| BoxSyncError::new("BOX_CONFIG_CHANGE_DECIDED", "This change has an unknown state.", 409).into())
    }
    /// Forget a destroyed box: stop its watches, drop its baseline, mark its pending sets stale.
    pub async fn forget_box(&self, box_id: &str) -> Result<()> {
        let runtime = self.runtimes.borrow().get(box_id).cloned();
        if let Some(runtime) = runtime {
            self.detach(&runtime);
            self.runtimes.borrow_mut().shift_remove(box_id);
        }
        self.store.load().await?;
        let mut changed = false;
        for set in self.store.pending(box_id) {
            let decided_at = self.now_iso()?;
            let mut set = set.borrow_mut();
            set.state = "stale".to_owned();
            set.decided_at = Some(Some(decided_at));
            changed = true;
        }
        if changed {
            self.store.save().await?;
            self.publish().await?;
        }
        self.baselines.forget(box_id).await
    }
    /// A host file under a box's watched roots changed: push now (what the host watchers trigger, debounced).
    pub async fn host_changed(&self, box_id: &str) -> Result<()> {
        let runtime = self.runtimes.borrow().get(box_id).cloned();
        match runtime {
            Some(runtime) => self.host_pass_now(&runtime).await,
            None => Ok(()),
        }
    }
    /// Wait for every queued operation of a box, or of every box (tests, shutdown), and persist the baselines.
    pub async fn idle(&self, box_id: Option<&str>) -> Result<()> {
        let runtimes: Vec<Rc<Runtime>> = match box_id {
            None => self.runtimes.borrow().values().cloned().collect(),
            Some(box_id) => self.runtimes.borrow().get(box_id).cloned().into_iter().collect(),
        };
        for runtime in runtimes {
            loop {
                let chain = runtime.chain.borrow().clone();
                chain.clone().await;
                if chain.ptr_eq(&runtime.chain.borrow()) {
                    break;
                }
            }
        }
        self.baselines.flush().await
    }
    /// Stop every watcher and timer; persist baselines.
    pub async fn close(&self) -> Result<()> {
        self.closed.set(true);
        let runtimes: Vec<Rc<Runtime>> = self.runtimes.borrow().values().cloned().collect();
        for runtime in &runtimes {
            self.detach(runtime);
        }
        self.idle(None).await
    }

    // Runtime plumbing

    fn runtime(&self, box_id: &str) -> Rc<Runtime> {
        let mut runtimes = self.runtimes.borrow_mut();
        if let Some(runtime) = runtimes.get(box_id) {
            return runtime.clone();
        }
        let runtime = Rc::new(Runtime {
            box_id: box_id.to_owned(),
            scopes: RefCell::default(),
            roots: RefCell::default(),
            collected: RefCell::default(),
            running: RefCell::default(),
            chain: RefCell::new(Promise::resolved(())),
            flush_timer: RefCell::default(),
            host_timer: RefCell::default(),
            box_event_timer: RefCell::default(),
            box_event_paths: RefCell::default(),
            host_targets: RefCell::default(),
            host_dirs: RefCell::default(),
            host_watchers: RefCell::default(),
            box_watches: RefCell::default(),
            connection: RefCell::default(),
            unbind: RefCell::default(),
            hub_unsub: RefCell::default(),
            linked: RefCell::default(),
            links_of: RefCell::default(),
            box_tops: RefCell::default(),
            no_links: Cell::new(false),
            no_tar: Cell::new(false),
            no_gzip: Cell::new(false),
            box_plugin_dirs: RefCell::default(),
        });
        runtimes.insert(box_id.to_owned(), runtime.clone());
        runtime
    }

    /// Run `operation` once everything queued on the box is over. It never starts before this returned.
    fn enqueue<T: Clone + 'static>(&self, runtime: &Runtime, operation: impl Future<Output = Result<T>> + 'static) -> Promise<Result<T>> {
        enqueue_on(&runtime.chain, async move {
            rt::promise::after_microtasks(1).await;
            operation.await
        })
    }

    /// Background work: failures are logged (by kind, never content).
    fn background(&self, runtime: &Rc<Runtime>, what: &'static str, operation: impl Future<Output = Result<()>> + 'static) {
        let queued = self.enqueue(runtime, operation);
        let (me, runtime) = (self.me(), runtime.clone());
        rt::spawn(async move {
            if let Err(error) = queued.await {
                me.warn(format!("box sync ({}): {what} failed: {}", runtime.box_id, error.message()));
            }
        })
        .detach();
    }

    fn require_connection(&self, box_id: &str) -> Result<Connection> {
        let connection = self.options.hub.get(box_id).filter(|connection| connection.connected());
        connection.ok_or_else(|| BoxSyncError::new("BOX_NOT_READY", "The box is not connected.", 409).into())
    }

    fn root_kind(&self, root: &str) -> SyncRootKind {
        sync_root_kind(root, Some(&self.prepared_root))
    }

    fn resolve_roots(&self, scope: &BoxSyncScope) -> Result<Vec<Rc<SyncRoot>>> {
        let mut roots: IndexMap<String, Rc<SyncRoot>> = IndexMap::new();
        for raw in &scope.config_roots {
            if !raw.starts_with('/') {
                return Err(BoxSyncError::new("BOX_INVALID_REQUEST", "Config roots must be absolute host paths.", 400).into());
            }
            let normalized = path::normalize(raw);
            let root = match normalized.trim_end_matches('/') {
                "" => "/",
                root => root,
            };
            let key = format!("{}:{root}", scope.agent);
            if roots.contains_key(&key) {
                continue;
            }
            let rule = sync_rule_for(scope.agent, self.root_kind(root));
            roots.insert(key.clone(), Rc::new(SyncRoot { key, root: root.to_owned(), agent: scope.agent, rule, link: None }));
        }
        Ok(roots.into_values().collect())
    }

    fn watched_roots(runtime: &Runtime) -> Vec<Rc<SyncRoot>> {
        let mut out: IndexMap<String, Rc<SyncRoot>> = IndexMap::new();
        for scope in runtime.scopes.borrow().values() {
            for root in &scope.roots {
                out.insert(root.key.clone(), root.clone());
            }
        }
        out.into_values().collect()
    }

    /// The watched roots and the linked roots they own: what host and box watchers cover.
    fn watch_targets(runtime: &Runtime) -> Vec<Rc<SyncRoot>> {
        let mut roots = Self::watched_roots(runtime);
        let mut keys: IndexSet<String> = roots.iter().map(|root| root.key.clone()).collect();
        for entry in runtime.linked.borrow().values() {
            if !keys.contains(&entry.root.key) && entry.owners.borrow().iter().any(|owner| keys.contains(owner)) {
                keys.insert(entry.root.key.clone());
                roots.push(entry.root.clone());
            }
        }
        roots
    }

    /// A root this runtime syncs (a scope root or a linked root), by key.
    fn root_by_key(runtime: &Runtime, key: &str) -> Option<Rc<SyncRoot>> {
        let own = runtime.roots.borrow().get(key).cloned();
        own.or_else(|| runtime.linked.borrow().get(key).map(|entry| entry.root.clone()))
    }

    fn root_of(&self, runtime: &Runtime, file: &StoredBoxConfigChangeFile) -> Option<Rc<SyncRoot>> {
        // A root synced now (a linked root's rule includes only its entry); else rebuilt from the record.
        let mut synced: Vec<Rc<SyncRoot>> = runtime.roots.borrow().values().cloned().collect();
        synced.extend(runtime.linked.borrow().values().map(|entry| entry.root.clone()));
        for root in synced {
            if file.root.as_ref().is_some_and(|known| *known != root.root) || file.agent.as_deref().is_some_and(|known| known != root.agent.as_str()) {
                continue;
            }
            if let Some(rel) = rel_of(&root.root, &file.path)
                && is_synced_rel(&root.rule, rel)
                && !runtime.links_of.borrow().get(&root.key).is_some_and(|links| links.contains_key(top_of(rel)))
            {
                return Some(root);
            }
        }
        if let (Some(root), Some(agent)) = (&file.root, &file.agent)
            && let Some(agent) = SyncAgent::from_name(agent)
        {
            let rule = sync_rule_for(agent, self.root_kind(root));
            return Some(Rc::new(SyncRoot { key: format!("{agent}:{root}"), root: root.clone(), agent, rule, link: None }));
        }
        runtime.roots.borrow().values().find(|root| rel_of(&root.root, &file.path).is_some()).cloned()
    }

    fn attach(&self, runtime: &Rc<Runtime>) {
        if runtime.connection.borrow().is_some() || runtime.hub_unsub.borrow().is_some() {
            return;
        }
        if let Some(connection) = self.options.hub.get(&runtime.box_id) {
            self.bind(runtime, connection);
            return;
        }
        let (me, bound) = (self.me(), runtime.clone());
        let unsub = self.options.hub.on_connection_change(Rc::new(move |box_id, connected| {
            if box_id != bound.box_id || !connected || bound.connection.borrow().is_some() {
                return;
            }
            let Some(next) = me.options.hub.get(box_id) else { return };
            let unsub = bound.hub_unsub.borrow_mut().take();
            if let Some(unsub) = unsub {
                unsub.off();
            }
            me.bind(&bound, next);
        }));
        *runtime.hub_unsub.borrow_mut() = Some(unsub);
    }

    fn bind(&self, runtime: &Rc<Runtime>, connection: Connection) {
        *runtime.connection.borrow_mut() = Some(connection.clone());
        let changes = {
            let (me, runtime, connection) = (self.me(), runtime.clone(), connection.clone());
            Rc::new(move |data: &Value| me.on_box_event(&runtime, &connection, data))
        };
        let status = {
            let (me, runtime, connection) = (self.me(), runtime.clone(), connection.clone());
            Rc::new(move |connected: bool| me.on_box_status(&runtime, &connection, connected))
        };
        let subscriptions = [connection.on_event("fs.change", changes), connection.on_status(status)];
        runtime.unbind.borrow_mut().extend(subscriptions);
        if connection.connected() {
            self.start_watching(runtime, connection, None);
        }
    }

    /// The host-only pass and the watches of a scope that is watched from now on; `roots` `None`: every watched one when it runs.
    fn start_watching(&self, runtime: &Rc<Runtime>, connection: Connection, roots: Option<Vec<Rc<SyncRoot>>>) {
        let (me, watched) = (self.me(), runtime.clone());
        self.background(runtime, "watch start", async move {
            me.store.load().await?;
            let roots = roots.unwrap_or_else(|| Self::watched_roots(&watched));
            me.pass_all(&watched, &connection, &roots, &PassOptions { mode: PassMode::Host, signal: None, on_progress: None }).await?;
            me.refresh_watches(&watched).await;
            Ok(())
        });
    }

    fn on_box_status(&self, runtime: &Rc<Runtime>, connection: &Connection, connected: bool) {
        Self::end_box_watches(runtime, connection);
        // What this connection learned about the box (its links, its orq-agent) is checked again.
        runtime.box_tops.borrow_mut().clear();
        runtime.no_tar.set(false);
        runtime.no_gzip.set(false);
        if !connected || self.closed.get() || runtime.scopes.borrow().is_empty() {
            return;
        }
        // Back: watches are gone on the box side; re-create them and compare everything.
        let (me, back, connection) = (self.me(), runtime.clone(), connection.clone());
        self.background(runtime, "reconnect pass", async move {
            me.store.load().await?;
            let roots: Vec<Rc<SyncRoot>> = back.roots.borrow().values().cloned().collect();
            me.pass_all(&back, &connection, &roots, &PassOptions { mode: PassMode::Full, signal: None, on_progress: None }).await?;
            me.refresh_watches(&back).await;
            if !back.collected.borrow().is_empty() {
                me.schedule_flush(&back);
            }
            Ok(())
        });
    }

    fn detach(&self, runtime: &Rc<Runtime>) {
        let unbind = std::mem::take(&mut *runtime.unbind.borrow_mut());
        for subscription in unbind {
            subscription.off();
        }
        let hub_unsub = runtime.hub_unsub.borrow_mut().take();
        if let Some(unsub) = hub_unsub {
            unsub.off();
        }
        let connection = runtime.connection.borrow_mut().take();
        for timer in [&runtime.flush_timer, &runtime.host_timer, &runtime.box_event_timer] {
            let timer = timer.borrow_mut().take();
            if let Some(timer) = timer {
                timer.clear();
            }
        }
        let watchers = std::mem::take(&mut *runtime.host_watchers.borrow_mut());
        for entry in watchers.values() {
            entry.watcher.close();
        }
        runtime.host_targets.borrow_mut().clear();
        runtime.host_dirs.borrow_mut().clear();
        if let Some(connection) = connection {
            Self::end_box_watches(runtime, &connection);
        }
    }

    /// Asked also while the link is down: a connection that replays watches on the next link forgets these at once.
    fn end_box_watches(runtime: &Runtime, connection: &Connection) {
        let watches = std::mem::take(&mut *runtime.box_watches.borrow_mut());
        for watch_id in watches.into_keys() {
            let connection = connection.clone();
            rt::spawn(async move {
                let _ = connection.request(box_methods::FsUnwatch, BoxFsUnwatchParams { watch_id }, BoxRequestOptions::default()).await;
            })
            .detach();
        }
    }

    // Watching

    /// Bring host and box watchers in line with the watched roots.
    async fn refresh_watches(&self, runtime: &Rc<Runtime>) {
        if self.closed.get() {
            return;
        }
        let roots = Self::watch_targets(runtime);
        self.refresh_host_watchers(runtime, &roots);
        let connection = runtime.connection.borrow().clone();
        let Some(connection) = connection.filter(|connection| connection.connected()) else { return };
        let mut wanted: IndexMap<String, Rc<SyncRoot>> = IndexMap::new();
        for root in &roots {
            if !root.rule.two_way {
                continue;
            }
            // A linked root's parent is not ours to watch: only its one entry is.
            if root.link.is_none() {
                wanted.insert(root.root.clone(), root.clone());
            }
            let links = runtime.links_of.borrow().get(&root.key).cloned();
            for top in &root.rule.include {
                if links.as_ref().is_some_and(|links| links.contains_key(top)) {
                    continue; // the linked root watches its target
                }
                let dir = format!("{}/{top}", root.root);
                let info = box_stat(&*connection, &dir, None).await.unwrap_or(None);
                if info.is_some_and(|info| info.kind == BoxFsKind::Dir) {
                    wanted.insert(dir, root.clone());
                }
            }
        }
        let have: IndexMap<String, String> = runtime.box_watches.borrow().iter().map(|(watch_id, entry)| (entry.dir.clone(), watch_id.clone())).collect();
        for (dir, watch_id) in &have {
            if wanted.contains_key(dir) {
                continue;
            }
            runtime.box_watches.borrow_mut().shift_remove(watch_id);
            let _ = connection.request(box_methods::FsUnwatch, BoxFsUnwatchParams { watch_id: watch_id.clone() }, BoxRequestOptions::default()).await;
        }
        for (dir, root) in wanted {
            if have.contains_key(&dir) {
                continue;
            }
            self.watch_counter.set(self.watch_counter.get() + 1);
            let watch_id = format!("orq-sync-{}-{}", runtime.box_id, self.watch_counter.get());
            // The root itself non-recursively (top-level files, new top-level dirs); each included dir recursively.
            let recursive = dir != root.root;
            runtime.box_watches.borrow_mut().insert(watch_id.clone(), BoxWatch { root, dir: dir.clone() });
            let watched = match box_path_of(&*connection, &dir) {
                Ok(path) => {
                    let ignore = Some(WATCH_IGNORE.iter().map(|name| (*name).to_owned()).collect());
                    let params = BoxFsWatchParams { watch_id: watch_id.clone(), path, recursive, ignore };
                    connection.request(box_methods::FsWatch, params, BoxRequestOptions::default()).await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = watched {
                runtime.box_watches.borrow_mut().shift_remove(&watch_id);
                self.warn(format!("box sync ({}): box watch failed ({}); relying on turn-end checks", runtime.box_id, error.message()));
            }
        }
    }

    fn refresh_host_watchers(&self, runtime: &Rc<Runtime>, roots: &[Rc<SyncRoot>]) {
        if self.options.watch_host == Some(false) {
            return;
        }
        struct Wanted {
            dir: String,
            recursive: bool,
            matchers: Vec<HostMatcher>,
        }
        let mut wanted: IndexMap<String, Wanted> = IndexMap::new();
        for root in roots {
            let targets = runtime.host_targets.borrow().get(&root.key).cloned().unwrap_or_default();
            for target in targets {
                let base = if target.logical == root.root { Some("") } else { rel_of(&root.root, &target.logical) };
                let Some(base) = base.map(str::to_owned) else { continue };
                let matcher: HostMatcher = match target.name {
                    Some(name) => Rc::new(move |filename| filename.is_none_or(|filename| filename == name)),
                    None => {
                        let root = root.clone();
                        Rc::new(move |filename| {
                            let Some(filename) = filename else { return true };
                            let rel = filename.replace('\\', "/");
                            is_synced_rel(&root.rule, &if base.is_empty() { rel } else { format!("{base}/{rel}") })
                        })
                    }
                };
                let key = format!("{}:{}", if target.recursive { "r" } else { "f" }, target.dir);
                let entry = wanted.entry(key).or_insert_with(|| Wanted { dir: target.dir, recursive: target.recursive, matchers: Vec::new() });
                entry.matchers.push(matcher);
            }
        }
        let gone: Vec<(String, Rc<HostWatcherEntry>)> =
            runtime.host_watchers.borrow().iter().filter(|(key, _)| !wanted.contains_key(*key)).map(|(key, entry)| (key.clone(), entry.clone())).collect();
        for (key, entry) in gone {
            entry.watcher.close();
            runtime.host_watchers.borrow_mut().shift_remove(&key);
        }
        for (key, want) in wanted {
            let existing = runtime.host_watchers.borrow().get(&key).cloned();
            if let Some(existing) = existing {
                *existing.matchers.borrow_mut() = want.matchers;
                continue;
            }
            let watcher = match watch_fs(&want.dir, WatchOptions { recursive: want.recursive, ..Default::default() }, |_| {}) {
                Ok(watcher) => watcher,
                Err(error) => {
                    self.warn(format!("box sync: cannot watch a host config dir ({})", error.code().unwrap_or("error")));
                    continue;
                }
            };
            let entry = Rc::new(HostWatcherEntry { watcher, matchers: RefCell::new(want.matchers) });
            // The map holds the entry for as long as it watches.
            let (me, watched, own) = (self.me(), runtime.clone(), Rc::downgrade(&entry));
            entry.watcher.on_change(move |event| {
                let Some(entry) = own.upgrade() else { return };
                let matchers = entry.matchers.borrow().clone();
                if matchers.iter().any(|matches| matches(Some(&event.filename))) {
                    me.schedule_host_pass(&watched);
                }
            });
            let (me, watched, own, own_key) = (self.me(), runtime.clone(), Rc::downgrade(&entry), key.clone());
            entry.watcher.on_error(move |_| {
                let Some(entry) = own.upgrade() else { return };
                entry.watcher.close();
                watched.host_watchers.borrow_mut().shift_remove(&own_key);
                // A watcher that died (dir replaced, inotify limit): the next pass recreates it.
                me.schedule_host_pass(&watched);
            });
            runtime.host_watchers.borrow_mut().insert(key, entry);
        }
    }

    fn schedule_host_pass(&self, runtime: &Rc<Runtime>) {
        if self.closed.get() || runtime.host_timer.borrow().is_some() {
            return;
        }
        let (me, due) = (self.me(), runtime.clone());
        let timer = set_timeout(self.host_debounce_ms, move || {
            due.host_timer.borrow_mut().take();
            me.host_pass_in_background(&due, "host pass failed");
        });
        *runtime.host_timer.borrow_mut() = Some(timer);
    }

    /// A [`Self::host_pass_now`] nobody waits for: a failure is logged as `failed`.
    fn host_pass_in_background(&self, runtime: &Rc<Runtime>, failed: &'static str) {
        let pass = self.host_pass_now(runtime);
        let (me, runtime) = (self.me(), runtime.clone());
        rt::spawn(async move {
            if let Err(error) = pass.await {
                me.warn(format!("box sync ({}): {failed}: {}", runtime.box_id, error.message()));
            }
        })
        .detach();
    }

    /// Queue a host-only pass over the watched roots (pushes host changes, recreates watchers).
    fn host_pass_now(&self, runtime: &Rc<Runtime>) -> Promise<Result<()>> {
        let (me, queued) = (self.me(), runtime.clone());
        self.enqueue(runtime, async move {
            let connection = queued.connection.borrow().clone();
            let Some(connection) = connection.filter(|connection| connection.connected() && !me.closed.get()) else { return Ok(()) };
            me.store.load().await?;
            let roots = Self::watched_roots(&queued);
            me.pass_all(&queued, &connection, &roots, &PassOptions { mode: PassMode::Host, signal: None, on_progress: None }).await?;
            me.refresh_watches(&queued).await;
            Ok(())
        })
    }

    fn on_box_event(&self, runtime: &Rc<Runtime>, connection: &Connection, event: &Value) {
        let watch = event.get("watchId").and_then(Value::as_str).and_then(|watch_id| runtime.box_watches.borrow().get(watch_id).cloned());
        let (Some(watch), Some(changes)) = (watch, event.get("changes").and_then(Value::as_array)) else { return };
        for change in changes {
            let host_path = change.get("path").and_then(Value::as_str).and_then(|path| box_to_host_path(&connection.paths(), path));
            // Denied and excluded paths (the box's own access-token files) are invisible: not even checked.
            let Some(host_path) = host_path else { continue };
            if !rel_of(&watch.root.root, &host_path).is_some_and(|rel| is_synced_rel(&watch.root.rule, rel)) {
                continue;
            }
            runtime.box_event_paths.borrow_mut().entry(watch.root.key.clone()).or_default().insert(host_path);
        }
        if runtime.box_event_timer.borrow().is_some() || runtime.box_event_paths.borrow().is_empty() {
            return;
        }
        let (me, due, connection) = (self.me(), runtime.clone(), connection.clone());
        let timer = set_timeout(self.box_event_debounce_ms, move || {
            due.box_event_timer.borrow_mut().take();
            let pending = std::mem::take(&mut *due.box_event_paths.borrow_mut());
            let (service, checked) = (me.clone(), due.clone());
            me.background(&due, "box change check", async move {
                if !connection.connected() {
                    return Ok(());
                }
                service.store.load().await?;
                let mut new_top_dir = false;
                for (key, paths) in pending {
                    let Some(root) = Self::root_by_key(&checked, &key) else { continue };
                    new_top_dir |= paths.iter().any(|path| rel_of(&root.root, path).is_some_and(|rel| !rel.contains('/') && root.rule.include.contains(rel)));
                    let options = PassOptions { mode: PassMode::Paths(paths), signal: None, on_progress: None };
                    service.pass(&checked, &connection, &root, &options).await?;
                }
                if new_top_dir {
                    service.refresh_watches(&checked).await;
                }
                Ok(())
            });
        });
        *runtime.box_event_timer.borrow_mut() = Some(timer);
    }

    /// Whether a turn runs in the box; drops marks older than `turn_mark_max_ms` first.
    fn turn_running(&self, runtime: &Runtime) -> bool {
        let oldest = self.now_ms() - self.turn_mark_max_ms;
        let lost: Vec<String> = runtime.running.borrow().iter().filter(|(_, marked_at)| **marked_at < oldest).map(|(id, _)| id.clone()).collect();
        for thread_id in lost {
            runtime.running.borrow_mut().shift_remove(&thread_id);
            self.warn(format!("box {}: the turn of {thread_id} never ended; its changes are grouped by the idle debounce again", runtime.box_id));
        }
        !runtime.running.borrow().is_empty()
    }

    fn clear_flush_timer(runtime: &Runtime) {
        let timer = runtime.flush_timer.borrow_mut().take();
        if let Some(timer) = timer {
            timer.clear();
        }
    }

    fn schedule_flush(&self, runtime: &Rc<Runtime>) {
        if self.turn_running(runtime) || self.closed.get() {
            return;
        }
        Self::clear_flush_timer(runtime);
        let (me, due) = (self.me(), runtime.clone());
        let timer = set_timeout(self.idle_flush_ms, move || {
            due.flush_timer.borrow_mut().take();
            let bound = due.connection.borrow().clone();
            let connection = bound.or_else(|| me.options.hub.get(&due.box_id));
            let Some(connection) = connection.filter(|connection| connection.connected()) else { return };
            if me.turn_running(&due) {
                return;
            }
            let (service, flushed) = (me.clone(), due.clone());
            me.background(&due, "idle flush", async move { service.flush(&flushed, &connection, None).await });
        });
        *runtime.flush_timer.borrow_mut() = Some(timer);
    }

    // The pass

    /// Pass `roots`, then every linked root they own (each once, after them: an account root's pass makes the box links its linked roots'
    /// files are reached through).
    async fn pass_all(&self, runtime: &Rc<Runtime>, connection: &Connection, roots: &[Rc<SyncRoot>], options: &PassOptions) -> Result<()> {
        let mut done: IndexSet<String> = IndexSet::new();
        for root in roots {
            if !done.insert(root.key.clone()) {
                continue;
            }
            throw_if_aborted(options.signal.as_ref())?;
            self.pass(runtime, connection, root, options).await?;
        }
        for root in roots {
            let targets: Vec<String> = runtime.links_of.borrow().get(&root.key).map(|links| links.values().cloned().collect()).unwrap_or_default();
            for target in targets {
                let linked = runtime.linked.borrow().get(&linked_root_key(root.agent, &target)).map(|entry| entry.root.clone());
                let Some(linked) = linked else { continue };
                if !done.insert(linked.key.clone()) {
                    continue;
                }
                throw_if_aborted(options.signal.as_ref())?;
                self.pass(runtime, connection, &linked, options).await?;
            }
        }
        Ok(())
    }

    /// Whether `root`'s top-level dir links may be mirrored in this box (module doc).
    fn mirrors_links(runtime: &Runtime, connection: &Connection, root: &SyncRoot) -> bool {
        root.rule.two_way
            && root.link.is_none()
            && !runtime.no_links.get()
            && connection.sys().os != BoxOs::Win32
            && connection.paths() == BoxPathMap::Identity
    }

    /// Record `root`'s mirrored links (from its host walk) and the linked roots they stand for.
    fn update_links(runtime: &Runtime, root: &SyncRoot, links: &IndexMap<String, String>) {
        let mut keys: IndexSet<String> = IndexSet::new();
        let mut linked = runtime.linked.borrow_mut();
        for (top, target) in links {
            let key = linked_root_key(root.agent, target);
            keys.insert(key.clone());
            let entry = linked.entry(key.clone()).or_insert_with(|| {
                let rule = rule_with_only(&root.rule, top);
                Rc::new(LinkedRoot {
                    root: Rc::new(SyncRoot { key, root: path::dirname(target), agent: root.agent, rule, link: Some(top.clone()) }),
                    owners: RefCell::default(),
                })
            });
            entry.owners.borrow_mut().insert(root.key.clone());
        }
        let mut links_of = runtime.links_of.borrow_mut();
        for target in links_of.get(&root.key).into_iter().flat_map(IndexMap::values) {
            let key = linked_root_key(root.agent, target);
            let Some(entry) = linked.get(&key).filter(|_| !keys.contains(&key)).cloned() else { continue };
            entry.owners.borrow_mut().shift_remove(&root.key);
            if entry.owners.borrow().is_empty() {
                // Nothing links it any more: no more passes nor watches (its box copy stays, unused).
                linked.shift_remove(&key);
                runtime.host_targets.borrow_mut().shift_remove(&key);
                runtime.host_dirs.borrow_mut().shift_remove(&key);
            }
        }
        links_of.insert(root.key.clone(), links.clone());
    }

    /// The rule a pass of `root` goes by: its own, and for a Claude account root (or one of its linked roots) with a `plugins/cache`, only the
    /// cache dirs an `installed_plugins.json` names (the host's, plus the box's read in `Full` passes and when a `Paths` pass covers it). A
    /// `Paths` pass whose box file names new dirs also looks at those dirs (returned as the paths to check; empty in the other modes).
    async fn pass_rule(&self, runtime: &Runtime, connection: &Connection, root: &SyncRoot, options: &PassOptions) -> Result<(SyncRule, IndexSet<String>)> {
        let rule = root.rule.clone();
        let (mut paths, is_paths) = match &options.mode {
            PassMode::Paths(paths) => (paths.clone(), true),
            PassMode::Full | PassMode::Host => (IndexSet::new(), false),
        };
        if rule.agent != SyncAgent::Claude || rule.kind != SyncRootKind::Account || !rule.include.contains("plugins") {
            return Ok((rule, paths));
        }
        // A mirrored `plugins` is its linked root's to filter (it was at the last walk; one that stopped being a link is filtered from the next
        // pass on).
        if runtime.links_of.borrow().get(&root.key).is_some_and(|links| links.contains_key("plugins")) {
            return Ok((rule, paths));
        }
        let list_path = format!("{}/{CLAUDE_INSTALLED_PLUGINS_REL}", root.root);
        // Unreadable: no filter (as without the file).
        let host_dirs: Option<Vec<String>> = match host_file_at(&root.root, &rule, &list_path, &self.deny_roots).await {
            Ok(Some(file)) => rt::fs::read_file(&file.real).await.ok().and_then(|data| installed_plugin_cache_dirs(&data)),
            Ok(None) | Err(_) => None,
        };
        let known = runtime.box_plugin_dirs.borrow().get(&root.key).cloned();
        let read_box = matches!(options.mode, PassMode::Full) || paths.iter().any(|path| is_inside_path(&list_path, path));
        if read_box
            && let Ok(bytes) = read_box_file(&**connection, &list_path, ReadBoxFileOptions { signal: options.signal.clone(), ..Default::default() }).await
        {
            let box_dirs: IndexSet<String> = bytes.and_then(|bytes| installed_plugin_cache_dirs(&bytes)).unwrap_or_default().into_iter().collect();
            if is_paths {
                let is_new = |dir: &&String| {
                    !known.as_ref().is_some_and(|known| known.contains(*dir)) && !host_dirs.as_ref().is_some_and(|dirs| dirs.contains(dir))
                };
                paths.extend(box_dirs.iter().filter(is_new).map(|dir| format!("{}/plugins/cache/{dir}", root.root)));
            }
            runtime.box_plugin_dirs.borrow_mut().insert(root.key.clone(), box_dirs);
        }
        let Some(host_dirs) = host_dirs else { return Ok((rule, paths)) };
        let mut allowed: IndexSet<String> = host_dirs.into_iter().collect();
        allowed.extend(runtime.box_plugin_dirs.borrow().get(&root.key).into_iter().flatten().cloned());
        Ok((rule_excluding(&rule, move |rel| is_uninstalled_plugin_cache(rel, Some(&allowed))), paths))
    }

    /// Compare one root and act (table in the module doc). Modes: `Full` walks both sides; `Host` walks the host and trusts the baseline for
    /// the box (a host-change push); `Paths` checks the given host paths (and box dirs among them) on both sides.
    async fn pass(&self, runtime: &Rc<Runtime>, connection: &Connection, root: &Rc<SyncRoot>, options: &PassOptions) -> Result<()> {
        if !connection.connected() {
            return Ok(());
        }
        let PassOptions { mode, signal, on_progress } = options;
        let signal = signal.as_ref();
        let progress = |done: usize, total: usize| {
            if let Some(on_progress) = on_progress {
                on_progress(BoxSyncProgress { root: root.root.clone(), done: done as i64, total: total as i64 });
            }
        };
        progress(0, 0);
        let ctx = CodecContext { paths: connection.paths() };
        let baseline = self.baselines.get(&runtime.box_id).await;
        let (rule, check_paths) = self.pass_rule(runtime, connection, root, options).await?;
        let rel = |path: &str| rel_of(&root.root, path).unwrap_or_default().to_owned();

        // Host side (`Paths` mode: looked up per candidate below).
        let mut host: IndexMap<String, HostFile> = IndexMap::new();
        let mut host_dirs: Rc<IndexSet<String>> = Rc::default();
        // Host paths whose state is not known (`HostTree::unreadable`): nothing at or below them is pushed, deleted or recorded.
        let mut unreadable: IndexSet<String> = IndexSet::new();
        // Box paths its agent may not read or change: nothing at or below them is sent, deleted, collected or recorded.
        let mut closed: IndexSet<String> = IndexSet::new();
        if !matches!(mode, PassMode::Paths(_)) {
            let mirror_link = Self::mirrors_links(runtime, connection, root).then(|| {
                let root = root.root.clone();
                let mirror: MirrorLink = Rc::new(move |name, real, root_real| {
                    path::basename(real) == name && !is_inside_path(real, root_real) && !is_inside_path(root_real, real) && !is_inside_path(&root, real)
                });
                mirror
            });
            let mut tree = walk_host(&root.root, &rule, &self.deny_roots, HostWalkOptions { mirror_link }).await;
            host = tree.files;
            host_dirs = Rc::new(tree.dirs);
            unreadable = tree.unreadable.into_iter().collect();
            Self::update_links(runtime, root, &tree.links);
            let verify = matches!(mode, PassMode::Full);
            let Some(closed_tops) = self.align_box_tops(runtime, connection, root, &tree.links, &host_dirs, &baseline, verify, signal).await? else {
                // This box cannot make links: everything is materialized here from now on.
                runtime.no_links.set(true);
                return Box::pin(self.pass(runtime, connection, root, options)).await;
            };
            closed = closed_tops;
            if let Some(link) = &root.link {
                // A linked root watches its one dir (the target), not the whole parent.
                let dir = format!("{}/{link}", root.root);
                tree.watch.retain(|target| target.logical != root.root);
                tree.watch.insert(0, HostWatchTarget { dir: dir.clone(), recursive: true, name: None, logical: dir });
            }
            runtime.host_targets.borrow_mut().insert(root.key.clone(), tree.watch);
            // A dir that appeared since the last walk may still be filling (a skill installed as mkdir, then its files): what lands in it before
            // its watcher exists raises no event, so the root gets one more host pass after the debounce.
            let before = runtime.host_dirs.borrow_mut().insert(root.key.clone(), host_dirs.clone());
            if before.is_some_and(|before| host_dirs.iter().any(|dir| !before.contains(dir))) {
                self.schedule_host_pass(runtime);
            }
        }
        // Mirrored entries are the linked roots' business: nothing below them is this root's.
        let links = runtime.links_of.borrow().get(&root.key).cloned().unwrap_or_default();
        let accept = |path: &str| rel_of(&root.root, path).is_some_and(|rel| !links.contains_key(top_of(rel)) && is_synced_rel(&rule, rel));
        // Box side (`Host` mode: the baseline stands for it).
        let mut in_box: Option<IndexMap<String, BoxFile>> = None;
        let mut box_dirs: IndexSet<String> = IndexSet::new();
        match mode {
            PassMode::Full => {
                let starts: Vec<String> = rule.include.iter().filter(|top| !links.contains_key(*top)).map(|top| format!("{}/{top}", root.root)).collect();
                let tree = walk_box(&**connection, &starts, &|path, _| accept(path), signal).await?;
                in_box = Some(tree.files);
                box_dirs = tree.dirs;
                closed.extend(tree.closed);
            }
            PassMode::Paths(_) => {
                let mut files = IndexMap::new();
                for path in &check_paths {
                    if accept(path) {
                        let tree = walk_box(&**connection, std::slice::from_ref(path), &|path, _| accept(path), signal).await?;
                        files.extend(tree.files);
                        closed.extend(tree.closed);
                    }
                }
                in_box = Some(files);
            }
            PassMode::Host => {}
        }
        if !closed.is_empty() {
            self.warn(format!("box sync ({}): {} box path(s) are closed to orq-agent; nothing is synced there", runtime.box_id, closed.len()));
        }
        let is_box_closed = |path: &str| closed.iter().any(|dir| is_inside_path(path, dir));

        // Candidates.
        let mut candidates: IndexSet<String> = host.keys().cloned().collect();
        candidates.extend(in_box.iter().flat_map(IndexMap::keys).cloned());
        for path in baseline.borrow().keys() {
            if rel_of(&root.root, path).is_none() || (matches!(mode, PassMode::Paths(_)) && !check_paths.iter().any(|p| is_inside_path(path, p))) {
                continue;
            }
            candidates.insert(path.clone());
        }
        if matches!(mode, PassMode::Paths(_)) {
            candidates.extend(check_paths.iter().filter(|path| accept(path)).cloned());
            for path in &candidates {
                match host_file_at(&root.root, &rule, path, &self.deny_roots).await {
                    Ok(Some(file)) => {
                        host.insert(path.clone(), file);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        unreadable.insert(path.clone());
                    }
                }
            }
        }
        let mut host_hash: IndexMap<String, Option<String>> = IndexMap::new();
        let mut removed_since: IndexSet<String> = IndexSet::new();
        for (path, file) in &host {
            match self.hashes.hash(file, &root.rule, &ctx).await {
                Ok(hash) => {
                    host_hash.insert(path.clone(), hash);
                }
                Err(error) if is_absent_error(&error) => {
                    removed_since.insert(path.clone());
                }
                Err(_) => {
                    unreadable.insert(path.clone());
                }
            }
        }
        if !removed_since.is_empty() {
            host.retain(|path, _| !removed_since.contains(path));
        }
        if !unreadable.is_empty() {
            let count = unreadable.len();
            self.warn(format!(
                "box sync ({}): {count} host path(s) could not be read or are over a sync limit; the box keeps its copies there",
                runtime.box_id
            ));
        }

        // Box view hashes.
        let mut box_hash: IndexMap<String, Option<String>> = IndexMap::new();
        let mut to_hash: Vec<String> = Vec::new();
        for path in &candidates {
            let known = baseline.borrow().get(path).cloned();
            let Some(files) = &in_box else {
                box_hash.insert(path.clone(), known.map(|known| known.h));
                continue;
            };
            let codec = root.rule.codec(&rel(path));
            match (files.get(path), known) {
                (None, _) => {
                    box_hash.insert(path.clone(), None);
                }
                (Some(file), Some(known)) if known.s == file.size as f64 && known.m == file.mtime_ms => {
                    box_hash.insert(path.clone(), Some(known.h));
                }
                (Some(_), _) if codec == SyncCodecId::Raw => to_hash.push(path.clone()),
                (Some(_), _) => {
                    let bytes = read_box_file(&**connection, path, ReadBoxFileOptions { signal: signal.cloned(), ..Default::default() }).await?;
                    // The box view may depend on the host copy (Codex's project trust: `codecs.rs`).
                    let mut host_bytes: Option<Bytes> = None;
                    if let Some(host_file) = host.get(path)
                        && !is_unreadable(&unreadable, &root.root, path)
                    {
                        match rt::fs::read_file(&host_file.real).await {
                            Ok(bytes) => host_bytes = Some(bytes.into()),
                            Err(error) if is_absent_error(&error) => {}
                            Err(_) => {
                                unreadable.insert(path.clone());
                            }
                        }
                    }
                    let hash = match bytes {
                        Some(bytes) => Some(sha256(sync_codec(codec).box_view(&bytes, host_bytes.as_ref(), &ctx)?)),
                        None => None,
                    };
                    box_hash.insert(path.clone(), hash);
                }
            }
        }
        if !to_hash.is_empty() {
            let items = to_hash.iter().map(|path| BoxHashItem { path: path.clone(), length: None }).collect();
            let mut hashed = (self.hasher)(connection.clone(), items, signal.cloned()).await?.into_iter();
            for path in to_hash {
                box_hash.insert(path, hashed.next().flatten());
            }
        }

        // Pending sets of this box, by path (newest set wins).
        struct Held {
            set: SharedChangeSet,
            host_hash: Option<String>,
            box_hash: Option<String>,
        }
        let mut pending: IndexMap<String, Held> = IndexMap::new();
        for set in self.store.pending(&runtime.box_id) {
            for file in &set.borrow().files {
                let held = Held { set: set.clone(), host_hash: file.host_hash.clone().flatten(), box_hash: file.box_hash.clone().flatten() };
                pending.insert(file.path.clone(), held);
            }
        }

        let mut pushes: Vec<String> = Vec::new();
        let mut removals: Vec<String> = Vec::new();
        let mut stale_sets: Vec<SharedChangeSet> = Vec::new();
        let mut sorted: Vec<String> = candidates.into_iter().collect();
        rt::sort::sort(&mut sorted);
        for path in sorted {
            if !accept(&path) || is_unreadable(&unreadable, &root.root, &path) || is_box_closed(&path) {
                continue;
            }
            let on_host = host.contains_key(&path);
            let hh = if on_host { host_hash.get(&path).cloned().flatten() } else { None };
            if on_host && hh.is_none() {
                continue; // unparseable config: never touched
            }
            let bh = box_hash.get(&path).cloned().flatten();
            if hh == bh {
                let Some(files) = &in_box else { continue }; // `Host` mode: unchanged on the host; says nothing about the box
                runtime.collected.borrow_mut().shift_remove(&path);
                match (hh, files.get(&path)) {
                    (Some(hh), Some(file)) => {
                        baseline.borrow_mut().insert(path, baseline_entry(&hh, file.size, file.mtime_ms));
                    }
                    _ => {
                        baseline.borrow_mut().shift_remove(&path);
                    }
                }
                continue;
            }
            if let Some(held) = pending.get(&path) {
                if held.host_hash != hh {
                    if !stale_sets.iter().any(|set| Rc::ptr_eq(set, &held.set)) {
                        stale_sets.push(held.set.clone());
                    }
                    if hh.is_none() { &mut removals } else { &mut pushes }.push(path);
                } else if in_box.is_some() && held.box_hash != bh {
                    runtime.collected.borrow_mut().insert(path, root.clone());
                }
                continue;
            }
            let box_made = match baseline.borrow().get(&path) {
                Some(known) => hh.as_ref() == Some(&known.h),
                None => hh.is_none(),
            };
            if !matches!(mode, PassMode::Host) && root.rule.two_way && box_made {
                // A box-made change: collected for approval, unless the CLI manages the file (left as the box has it).
                if rule.host_only(&rel(&path)) {
                    runtime.collected.borrow_mut().shift_remove(&path);
                } else {
                    runtime.collected.borrow_mut().insert(path, root.clone());
                }
                continue;
            }
            runtime.collected.borrow_mut().shift_remove(&path);
            if hh.is_none() { &mut removals } else { &mut pushes }.push(path);
        }

        // Sending: progress per file sent.
        let sent = Rc::new(Cell::new(0usize));
        let sent_one: Rc<dyn Fn()> = {
            let (sent, total, on_progress, root) = (sent.clone(), pushes.len(), on_progress.clone(), root.root.clone());
            Rc::new(move || {
                sent.set(total.min(sent.get() + 1));
                if let Some(on_progress) = &on_progress {
                    on_progress(BoxSyncProgress { root: root.clone(), done: sent.get() as i64, total: total as i64 });
                }
            })
        };
        if !pushes.is_empty() {
            progress(0, pushes.len());
        }
        let raw: Vec<String> = pushes.iter().filter(|path| rule.codec(&rel(path)) == SyncCodecId::Raw).cloned().collect();
        if raw.len() >= self.bulk_min_files && !runtime.no_tar.get() {
            if self.push_tar(runtime, connection, root, &raw, &host, &host_hash, &baseline, sent_one.clone(), signal).await? {
                let done: IndexSet<&String> = raw.iter().collect();
                pushes.retain(|path| !done.contains(path));
                // The extracting tar made every dir on the way to what it wrote.
                for path in &raw {
                    box_dirs.extend(dirs_above(&root.root, path));
                }
            } else {
                sent.set(0);
            }
        }
        for_each_limited(&pushes, PUSH_CONCURRENCY, async |path: &String| {
            throw_if_aborted(signal)?;
            if let (Some(file), Some(Some(hash))) = (host.get(path), host_hash.get(path))
                && let Err(error) = self.push_to_box(connection, root, path, file, hash, &baseline, &ctx).await
            {
                if !connection.connected() {
                    return Err(error);
                }
                self.warn(format!("box sync ({}): pushing {path} failed: {}", runtime.box_id, error.message()));
            }
            sent_one();
            Ok(())
        })
        .await?;
        for_each_limited(&removals, PUSH_CONCURRENCY, async |path: &String| {
            if let Err(error) = remove_box_path(&**connection, path, false).await {
                if !connection.connected() {
                    return Err(error);
                }
                // Its baseline entry stays: the next pass tries again.
                self.warn(format!("box sync ({}): removing {path} failed: {}", runtime.box_id, error.message()));
                return Ok(());
            }
            baseline.borrow_mut().shift_remove(path);
            Ok(())
        })
        .await?;
        if matches!(mode, PassMode::Full) {
            // Not in CLI-managed trees: the box CLI's own layout there stands (files sent make their dirs).
            let is_missing = |dir: &&String| !box_dirs.contains(*dir) && !is_box_closed(dir) && !rule.host_only(&rel(dir));
            let missing: Vec<&String> = host_dirs.iter().filter(is_missing).collect();
            for_each_limited(&missing, PUSH_CONCURRENCY, async |dir: &&String| {
                let params = BoxFsMkdirParams { path: box_path_of(&**connection, dir)?, recursive: Some(true), ..Default::default() };
                if let Err(error) = connection.request(box_methods::FsMkdir, params, BoxRequestOptions::default()).await {
                    if !connection.connected() {
                        return Err(error);
                    }
                    self.warn(format!("box sync ({}): making {dir} failed: {}", runtime.box_id, error.message()));
                }
                Ok(())
            })
            .await?;
        }
        if !removals.is_empty() {
            self.prune_empty_box_dirs(connection, root, &removals, &host_dirs).await;
        }
        for set in &stale_sets {
            self.mark_stale(runtime, set, Some(root)).await?;
        }
        self.baselines.mark_dirty(&runtime.box_id);
        if !runtime.collected.borrow().is_empty() {
            self.schedule_flush(runtime);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn push_to_box(
        &self,
        connection: &Connection,
        root: &SyncRoot,
        path: &str,
        host_file: &HostFile,
        hash: &str,
        baseline: &SharedBaselines,
        ctx: &CodecContext,
    ) -> Result<()> {
        let codec_id = root.rule.codec(&host_file.rel);
        if codec_id == SyncCodecId::Raw {
            // Streamed; a host write racing it changes the host hash, so the next pass pushes again. Raw files keep their mode (exec bits matter).
            let data = (*create_read_stream(&host_file.real, ReadStreamOptions::default())).clone();
            write_box_file(&**connection, path, data.into(), host_file.mode).await?;
        } else {
            // The box CLI's own state in its copy is kept (`.claude.json`; Codex's project trust).
            let current = match codec_id {
                SyncCodecId::ClaudeJson | SyncCodecId::CodexToml => read_box_file(&**connection, path, ReadBoxFileOptions::default()).await?,
                _ => None,
            };
            let host_bytes: Bytes = rt::fs::read_file(&host_file.real).await?.into();
            let Some(data) = sync_codec(codec_id).to_box(&host_bytes, current.as_ref(), ctx)? else { return Ok(()) };
            // Derived (secret-blanked) copies are private.
            write_box_file(&**connection, path, data.into(), 0o600).await?;
        }
        if let Some(info) = box_stat(&**connection, path, None).await? {
            baseline.borrow_mut().insert(path.to_owned(), baseline_entry(hash, info.size, info.mtime_ms));
        }
        Ok(())
    }

    /// Send raw files as one tar stream (gzipped unless this box's `orq-agent` cannot inflate it) and record each one's box size and mtime from
    /// one concurrent listing of their dirs. False (and nothing recorded) when the box could not extract it: the caller sends them one by one.
    #[allow(clippy::too_many_arguments)]
    async fn push_tar(
        &self,
        runtime: &Runtime,
        connection: &Connection,
        root: &SyncRoot,
        paths: &[String],
        host: &IndexMap<String, HostFile>,
        host_hash: &IndexMap<String, Option<String>>,
        baseline: &SharedBaselines,
        on_file: Rc<dyn Fn()>,
        signal: Option<&AbortSignal>,
    ) -> Result<bool> {
        let files: Vec<BoxTarFile> = paths
            .iter()
            .filter_map(|path| host.get(path).map(|file| BoxTarFile { path: path.clone(), source: file.real.clone(), mode: file.mode }))
            .collect();
        let mut written: Option<IndexMap<String, i64>> = None;
        let attempts: &[bool] = if runtime.no_gzip.get() { &[false] } else { &[true, false] };
        for &gzip in attempts {
            let options = WriteBoxTarOptions { gzip, signal: signal.cloned(), on_file: Some(on_file.clone()) };
            let error = match write_box_tar(&**connection, &root.root, &files, options).await {
                Ok(sizes) => {
                    written = Some(sizes);
                    break;
                }
                Err(error) => error,
            };
            if !connection.connected() || signal.is_some_and(AbortSignal::aborted) {
                return Err(error);
            }
            let reason = error.message();
            if gzip {
                runtime.no_gzip.set(true);
                self.warn(format!("box sync ({}): a gzipped bulk push failed ({reason}); sending it plain", runtime.box_id));
            } else {
                runtime.no_tar.set(true);
                self.warn(format!("box sync ({}): a bulk push failed ({reason}); sending files one by one", runtime.box_id));
            }
        }
        let Some(written) = written else { return Ok(false) };
        let box_files = stat_box_files(&**connection, paths, signal).await?;
        let mut baseline = baseline.borrow_mut();
        for path in paths {
            // A file the box shows at another size than was sent is not known: the next pass hashes it.
            if let (Some(bytes), Some(info), Some(Some(hash))) = (written.get(path), box_files.get(path), host_hash.get(path))
                && info.size == *bytes
            {
                baseline.insert(path.clone(), baseline_entry(hash, info.size, info.mtime_ms));
            }
        }
        Ok(true)
    }

    /// Make the box's top-level entries of `root` take the host's shape (module doc): a mirrored link is the same link in the box, pointing at
    /// the box copy of its target; a host dir is never a link in the box. `verify` (full passes) checks the box even where this connection
    /// already did. Answers the top-level paths closed to the box's agent, which are left alone; `None` when the box could not make a link.
    #[allow(clippy::too_many_arguments)]
    async fn align_box_tops(
        &self,
        runtime: &Rc<Runtime>,
        connection: &Connection,
        root: &Rc<SyncRoot>,
        links: &IndexMap<String, String>,
        host_dirs: &IndexSet<String>,
        baseline: &SharedBaselines,
        verify: bool,
        signal: Option<&AbortSignal>,
    ) -> Result<Option<IndexSet<String>>> {
        if root.link.is_some() {
            return Ok(Some(IndexSet::new()));
        }
        let tops: Vec<&String> =
            root.rule.include.iter().filter(|top| links.contains_key(*top) || host_dirs.contains(&format!("{}/{top}", root.root))).collect();
        let linked = Cell::new(true);
        let connection_ref = &**connection;
        let align = async |top: &String, path: String| -> Result<()> {
            let target = links.get(top);
            let want = target.map_or_else(|| "dir".to_owned(), |target| format!("link:{target}"));
            if target.is_some() {
                Self::drop_baseline_below(baseline, &path, None); // leftovers of a materialized copy
            }
            if !verify && runtime.box_tops.borrow().get(&path) == Some(&want) {
                return Ok(());
            }
            let box_path = box_path_of(connection_ref, &path)?;
            let params = BoxFsStatParams { path: box_path.clone(), follow_symlinks: Some(false) };
            let info = connection.request(box_methods::FsStat, params, aborting(signal)).await?;
            let kind = info.map(|info| info.kind);
            let Some(target) = target else {
                if kind == Some(BoxFsKind::Symlink) {
                    remove_box_path(connection_ref, &path, false).await?;
                }
                runtime.box_tops.borrow_mut().insert(path, want);
                return Ok(());
            };
            match kind {
                Some(BoxFsKind::Symlink) => {
                    if self.same_box_dir(connection, &path, target, signal).await? {
                        runtime.box_tops.borrow_mut().insert(path, want);
                        return Ok(());
                    }
                    remove_box_path(connection_ref, &path, false).await?;
                }
                Some(BoxFsKind::Dir) => {
                    // A copy an earlier sync materialized (or the box made): it becomes the target's box copy when there is none yet, else it
                    // goes. Pending sets naming its files go stale.
                    self.retire_box_tree(runtime, root, &path).await?;
                    let mut there = box_stat(connection_ref, target, signal).await?;
                    if there.as_ref().is_some_and(|there| there.kind == BoxFsKind::Dir) {
                        let params = BoxPathParams { path: box_path_of(connection_ref, target)? };
                        let entries = connection.request(box_methods::FsReaddir, params, aborting(signal)).await.ok();
                        if entries.is_some_and(|entries| entries.is_empty()) {
                            remove_box_path(connection_ref, target, true).await?;
                            there = None;
                        }
                    }
                    let mut moved = false;
                    if there.is_none() {
                        let params = BoxAgentEnsurePathsParams { paths: vec![box_path_of(connection_ref, &path::dirname(target))?] };
                        connection.request(box_methods::AgentEnsurePaths, params, aborting(signal)).await?;
                        let params = BoxFsRenameParams { from: box_path.clone(), to: box_path_of(connection_ref, target)?, ..Default::default() };
                        moved = connection.request(box_methods::FsRename, params, aborting(signal)).await.is_ok();
                    }
                    if !moved {
                        remove_box_path(connection_ref, &path, true).await?;
                    }
                    Self::drop_baseline_below(baseline, &path, moved.then_some(target.as_str()));
                }
                Some(_) => remove_box_path(connection_ref, &path, false).await?,
                None => {}
            }
            // The link first: a box that cannot make one is left with nothing new.
            let make = async || -> Result<()> {
                let params = BoxFsSymlinkParams { target: box_path_of(connection_ref, target)?, path: box_path.clone() };
                connection.request(box_methods::FsSymlink, params, aborting(signal)).await?;
                let params = BoxAgentEnsurePathsParams { paths: vec![box_path_of(connection_ref, target)?] };
                connection.request(box_methods::AgentEnsurePaths, params, aborting(signal)).await
            };
            if let Err(error) = make().await {
                // EPERM is also what a file system without links answers.
                if !connection.connected() || signal.is_some_and(AbortSignal::aborted) || error.code() == Some("EACCES") {
                    return Err(error);
                }
                self.warn(format!(
                    "box sync ({}): cannot make a link in the box ({}); shared dirs are copied per account there",
                    runtime.box_id,
                    error.message()
                ));
                linked.set(false);
                return Ok(());
            }
            runtime.box_tops.borrow_mut().insert(path, want);
            Ok(())
        };
        let closed: RefCell<IndexSet<String>> = RefCell::default();
        for_each_limited(&tops, PUSH_CONCURRENCY, async |top: &&String| {
            let path = format!("{}/{top}", root.root);
            match align(top, path.clone()).await {
                Err(error) if is_closed_error(&error) && connection.connected() && !signal.is_some_and(AbortSignal::aborted) => {
                    runtime.box_tops.borrow_mut().shift_remove(&path);
                    closed.borrow_mut().insert(path);
                    Ok(())
                }
                aligned => aligned,
            }
        })
        .await?;
        Ok(linked.get().then(|| closed.into_inner()))
    }

    /// Whether the box's `path` (a link) leads to the box's `target` dir.
    async fn same_box_dir(&self, connection: &Connection, path: &str, target: &str, signal: Option<&AbortSignal>) -> Result<bool> {
        let connection_ref = &**connection;
        let (via, real) = rt::promise::finish2(box_stat(connection_ref, path, signal), box_stat(connection_ref, target, signal)).await?;
        let (Some(via), Some(real)) = (via, real) else { return Ok(false) };
        if via.kind != BoxFsKind::Dir || real.kind != BoxFsKind::Dir {
            return Ok(false);
        }
        if let (Some(via), Some(real)) = (via.identity, real.identity) {
            return Ok(via == real);
        }
        let resolve = async |box_path: String| connection.request(box_methods::FsRealpath, BoxPathParams { path: box_path }, aborting(signal)).await.ok();
        let (path, target) = (box_path_of(connection_ref, path)?, box_path_of(connection_ref, target)?);
        let (a, b) = futures::join!(resolve(path), resolve(target));
        Ok(a.is_some() && a == b)
    }

    /// Baseline entries below `dir` go, or move below `move_to` (where the box's copy went).
    fn drop_baseline_below(baseline: &SharedBaselines, dir: &str, move_to: Option<&str>) {
        let mut baseline = baseline.borrow_mut();
        let mut gone: Vec<(String, BoxSyncBaselineEntry)> = Vec::new();
        baseline.retain(|path, entry| {
            let below = path != dir && is_inside_path(path, dir);
            if below && move_to.is_some() {
                gone.push((path.clone(), entry.clone()));
            }
            !below
        });
        let Some(move_to) = move_to else { return };
        for (path, entry) in gone {
            baseline.entry(format!("{move_to}{}", &path[dir.len()..])).or_insert(entry);
        }
    }

    /// A box dir stops being `root`'s: pending sets naming files in it go stale; nothing in it stays collected.
    async fn retire_box_tree(&self, runtime: &Runtime, root: &Rc<SyncRoot>, dir: &str) -> Result<()> {
        for set in self.store.pending(&runtime.box_id) {
            let touched = set.borrow().files.iter().any(|file| is_inside_path(&file.path, dir));
            if touched {
                self.mark_stale(runtime, &set, Some(root)).await?;
            }
        }
        runtime.collected.borrow_mut().retain(|path, _| !is_inside_path(path, dir));
        Ok(())
    }

    /// Remove box dirs that a deletion emptied and that the host no longer has.
    async fn prune_empty_box_dirs(&self, connection: &Connection, root: &SyncRoot, removed: &[String], host_dirs: &IndexSet<String>) {
        let dirs: IndexSet<String> = removed.iter().flat_map(|path| dirs_above(&root.root, path)).collect();
        let mut dirs: Vec<String> = dirs.into_iter().collect();
        rt::sort::sort_by(&mut dirs, |a, b| rt::str16::len(b).cmp(&rt::str16::len(a)));
        for dir in dirs {
            if host_dirs.contains(&dir) {
                continue;
            }
            // Kept unless the host dir is known to be absent (an unreadable one may still be there).
            let Ok(info) = or_absent(rt::fs::stat(&dir).await) else { continue };
            if info.is_some_and(|info| info.is_directory()) {
                continue;
            }
            let Ok(path) = box_path_of(&**connection, &dir) else { continue };
            let entries = connection.request(box_methods::FsReaddir, BoxPathParams { path }, BoxRequestOptions::default()).await;
            if entries.is_ok_and(|entries| entries.is_empty()) {
                let _ = remove_box_path(&**connection, &dir, true).await;
            }
        }
    }

    async fn mark_stale(&self, runtime: &Runtime, set: &SharedChangeSet, root: Option<&Rc<SyncRoot>>) -> Result<()> {
        if set.borrow().state != "pending" {
            return Ok(());
        }
        let decided_at = self.now_iso()?;
        let files = {
            let mut set = set.borrow_mut();
            set.state = "stale".to_owned();
            set.decided_at = Some(Some(decided_at));
            set.files.clone()
        };
        // The set's other files are box changes no set covers now: look at them again.
        for file in files {
            let own = root.filter(|root| rel_of(&root.root, &file.path).is_some()).cloned();
            if let Some(root) = own.or_else(|| self.root_of(runtime, &file)) {
                runtime.collected.borrow_mut().insert(file.path, root);
            }
        }
        self.store.update(set.clone()).await?;
        self.publish().await
    }

    // Change sets

    async fn observe(&self, connection: &Connection, root: &SyncRoot, path: &str) -> Result<Option<Observed>> {
        let Some(rel) = rel_of(&root.root, path).filter(|rel| is_synced_rel(&root.rule, rel)) else { return Ok(None) };
        let ctx = CodecContext { paths: connection.paths() };
        let codec_id = root.rule.codec(rel);
        let codec = sync_codec(codec_id);
        let host_file = host_file_at(&root.root, &root.rule, path, &self.deny_roots).await?;
        let host_bytes: Option<Bytes> = match &host_file {
            Some(file) => Some(rt::fs::read_file(&file.real).await?.into()),
            None => None,
        };
        let host_view = match &host_bytes {
            Some(bytes) => codec.host_view(bytes, &ctx)?,
            None => None,
        };
        let box_file = box_stat(&**connection, path, None).await?.filter(|info| info.kind == BoxFsKind::File);
        let too_large = codec_id == SyncCodecId::Raw && box_file.as_ref().is_some_and(|file| file.size > DIFF_READ_MAX_BYTES);
        let (mut box_bytes, mut box_view, mut bh) = (None, None, None);
        if box_file.is_some() && !too_large {
            box_bytes = read_box_file(&**connection, path, ReadBoxFileOptions::default()).await?;
            box_view = match &box_bytes {
                Some(bytes) => Some(codec.box_view(bytes, host_bytes.as_ref(), &ctx)?),
                None => None,
            };
            bh = box_view.as_ref().map(sha256);
        } else if box_file.is_some() {
            let hashes = (self.hasher)(connection.clone(), vec![BoxHashItem { path: path.to_owned(), length: None }], None).await?;
            bh = hashes.into_iter().next().flatten();
        }
        Ok(Some(Observed {
            rel: rel.to_owned(),
            host_file,
            hh: host_view.as_ref().map(sha256),
            box_mode: box_file.as_ref().map(|file| file.mode),
            box_size: box_file.as_ref().map_or(0, |file| file.size),
            box_mtime_ms: box_file.as_ref().map_or(0.0, |file| file.mtime_ms),
            box_bytes,
            box_view,
            bh,
            too_large,
            unsyncable: host_bytes.is_some() && host_view.is_none(),
            host_bytes,
            host_view,
        }))
    }

    /// Everything collected becomes one pending set (files that went back in sync are dropped).
    async fn flush(&self, runtime: &Runtime, connection: &Connection, thread_id: Option<String>) -> Result<()> {
        Self::clear_flush_timer(runtime);
        if runtime.collected.borrow().is_empty() || !connection.connected() {
            return Ok(());
        }
        let mut collected: Vec<(String, Rc<SyncRoot>)> = std::mem::take(&mut *runtime.collected.borrow_mut()).into_iter().collect();
        rt::sort::sort_by(&mut collected, |(a, _), (b, _)| rt::intl::locale_compare(a, b));
        let baseline = self.baselines.get(&runtime.box_id).await;
        let mut pending_hashes: IndexMap<String, Option<String>> = IndexMap::new();
        for set in self.store.pending(&runtime.box_id) {
            pending_hashes.extend(set.borrow().files.iter().map(|file| (file.path.clone(), file.box_hash.clone().flatten())));
        }
        let mut files: Vec<StoredBoxConfigChangeFile> = Vec::new();
        for (path, root) in collected {
            let seen = match self.observe(connection, &root, &path).await {
                Ok(seen) => seen,
                Err(error) if !connection.connected() => return Err(error),
                Err(error) => {
                    // An unreadable host copy: no card can say what changed; the next full pass looks again.
                    self.warn(format!("box sync ({}): a box change could not be compared: {}", runtime.box_id, error.message()));
                    continue;
                }
            };
            let Some(seen) = seen.filter(|seen| !seen.unsyncable) else { continue };
            if seen.hh == seen.bh {
                match &seen.bh {
                    None => baseline.borrow_mut().shift_remove(&path),
                    Some(bh) => baseline.borrow_mut().insert(path, baseline_entry(bh, seen.box_size, seen.box_mtime_ms)),
                };
                continue;
            }
            if pending_hashes.get(&path) == Some(&seen.bh) {
                continue; // already waiting
            }
            let change = match (&seen.hh, &seen.bh) {
                (None, _) => "added",
                (_, None) => "deleted",
                _ => "modified",
            };
            let before = seen.host_view.as_deref().unwrap_or_default();
            let after = seen.box_view.as_deref().unwrap_or_default();
            let binary = !seen.too_large && (looks_binary(before) || looks_binary(after));
            let mut diff = String::new();
            let mut truncated = false;
            if seen.too_large {
                diff = format!("({} bytes: too large to show)", seen.box_size);
                truncated = true;
            } else if !binary {
                diff = unified_diff(&rt::buffer::to_utf8(before), &rt::buffer::to_utf8(after), &format!("a{path}"), &format!("b{path}"));
                if rt::str16::len(&diff) > BOX_CONFIG_DIFF_MAX_CHARS {
                    diff = rt::str16::head(&diff, BOX_CONFIG_DIFF_MAX_CHARS).to_owned();
                    truncated = true;
                }
            }
            // A deletion runs nothing on the host.
            let executable = change != "deleted" && {
                let keys = executable_config_keys(root.agent, &seen.rel);
                let codec = sync_codec(root.rule.codec(&seen.rel));
                is_executable_change(&ExecutableChangeInput {
                    rule: &root.rule,
                    rel: &seen.rel,
                    mode: seen.box_mode.or(seen.host_file.as_ref().map(|file| file.mode)),
                    content: seen.box_bytes.as_deref(),
                    config_keys_changed: codec.executable_keys_changed(seen.host_view.as_ref(), seen.box_view.as_ref(), &keys)?,
                })
            };
            files.push(StoredBoxConfigChangeFile {
                path,
                change: change.to_owned(),
                executable: Some(executable),
                diff: Some(diff),
                truncated: Some(truncated),
                binary: Some(binary),
                host_hash: Some(seen.hh),
                box_hash: Some(seen.bh),
                root: Some(root.root.clone()),
                agent: Some(root.agent.to_string()),
                ..Default::default()
            });
        }
        self.baselines.mark_dirty(&runtime.box_id);
        if files.is_empty() {
            return Ok(());
        }
        self.store
            .add(StoredBoxConfigChangeSet {
                id: rt::crypto::random_uuid(),
                box_id: runtime.box_id.clone(),
                thread_id: Some(thread_id),
                created_at: self.now_iso()?,
                decided_at: Some(None),
                state: "pending".to_owned(),
                files,
                ..Default::default()
            })
            .await?;
        self.publish().await
    }

    async fn decide_now(&self, runtime: &Rc<Runtime>, connection: &Connection, id: &str, decision: BoxConfigChangeDecision) -> Result<SharedChangeSet> {
        let set = self.store.get(id).ok_or_else(|| BoxSyncError::new("BOX_CONFIG_CHANGE_NOT_FOUND", "No such box config change.", 404))?;
        if set.borrow().state != "pending" {
            return Ok(set);
        }
        let baseline = self.baselines.get(&runtime.box_id).await;
        let ctx = CodecContext { paths: connection.paths() };

        struct Item {
            path: String,
            root: Rc<SyncRoot>,
            seen: Observed,
        }
        let mut items: Vec<Item> = Vec::new();
        let mut stale: Vec<Item> = Vec::new();
        let files = set.borrow().files.clone();
        for file in files {
            let Some(root) = self.root_of(runtime, &file) else { continue };
            // `None`: no longer a synced path (rules or deny list), never applied.
            let seen = match self.observe(connection, &root, &file.path).await {
                Ok(seen) => seen,
                Err(error) if !connection.connected() => return Err(error),
                // Neither side of the decision is safe without both copies (an unreadable host file, or one over the size limit).
                Err(error) => {
                    return Err(BoxSyncError::new("BOX_SYNC_FAILED", format!("Not decided: {}: {}", file.path, error.message()), 500).into());
                }
            };
            let Some(seen) = seen else { continue };
            // A host copy that is what the box has is approved as it is (an earlier try wrote it). A config that does not parse has no hash
            // either, but it is there: not the box's deletion.
            let applied = decision == BoxConfigChangeDecision::Approve && seen.hh == seen.bh && !seen.unsyncable;
            let (host_moved, box_same) = (seen.hh != file.host_hash.flatten() && !applied, seen.bh == file.box_hash.flatten());
            let item = Item { path: file.path, root, seen };
            if host_moved {
                stale.push(item);
            } else if box_same {
                items.push(item);
            }
            // else: the box copy moved on since; a newer change covers it.
        }

        if !stale.is_empty() {
            // Host wins: the stale files get the host's version; the rest are looked at again.
            for Item { path, root, seen } in &stale {
                self.revert_box(connection, root, path, seen, &baseline, &ctx).await?;
            }
            self.mark_stale(runtime, &set, None).await?;
            for item in &stale {
                runtime.collected.borrow_mut().shift_remove(&item.path);
            }
            self.baselines.mark_dirty(&runtime.box_id);
            if !runtime.collected.borrow().is_empty() {
                self.schedule_flush(runtime);
            }
            return Ok(set);
        }

        let approved = decision == BoxConfigChangeDecision::Approve;
        let mut failures: Vec<String> = Vec::new();
        for Item { path, root, seen } in &items {
            if !approved {
                self.revert_box(connection, root, path, seen, &baseline, &ctx).await?;
            } else if let Err(error) = self.apply_to_host(connection, root, path, seen, &baseline, &ctx).await {
                if !connection.connected() {
                    return Err(error);
                }
                failures.push(format!("{path}: {}", error.message()));
            }
        }
        if !failures.is_empty() {
            // The set stays pending: it can be approved again, or denied.
            self.baselines.mark_dirty(&runtime.box_id);
            let reasons = failures.join("; ");
            self.warn(format!("box sync ({}): an approved change was not applied: {reasons}", runtime.box_id));
            return Err(BoxSyncError::new("BOX_SYNC_FAILED", format!("Not written to this host: {reasons}"), 500).into());
        }
        let decided_at = self.now_iso()?;
        {
            let mut set = set.borrow_mut();
            set.state = if approved { "approved" } else { "denied" }.to_owned();
            set.decided_at = Some(Some(decided_at));
        }
        self.store.update(set.clone()).await?;
        self.baselines.mark_dirty(&runtime.box_id);
        self.publish().await?;
        if approved {
            // Every other box with these roots gets the host's new version.
            let others: Vec<Rc<Runtime>> = self.runtimes.borrow().values().cloned().collect();
            for other in others {
                if !Rc::ptr_eq(&other, runtime) && !other.scopes.borrow().is_empty() {
                    self.host_pass_in_background(&other, "pushing an approved change failed");
                }
            }
        }
        Ok(set)
    }

    /// Write the box's version of one file to the host (or delete it there).
    async fn apply_to_host(
        &self,
        connection: &Connection,
        root: &SyncRoot,
        path: &str,
        seen: &Observed,
        baseline: &SharedBaselines,
        ctx: &CodecContext,
    ) -> Result<()> {
        let Some(bh) = &seen.bh else {
            if let Some(file) = &seen.host_file {
                if is_denied_real_path(&file.real, &self.deny_roots) {
                    return Err(Error::new("its host path is denied"));
                }
                rt::fs::rm(&file.real, RmOptions::FORCE).await?;
            }
            baseline.borrow_mut().shift_remove(path);
            return Ok(());
        };
        let target = match &seen.host_file {
            Some(file) => file.real.clone(),
            None => host_write_target(path).await,
        };
        if is_denied_real_path(&target, &self.deny_roots) {
            return Err(Error::new("its host path is denied"));
        }
        let mode = match &seen.host_file {
            Some(file) => file.mode,
            None if seen.box_mode.is_some_and(|mode| mode & 0o111 != 0) => 0o700,
            None => 0o600,
        };
        if seen.too_large {
            // Too large to read for the card (raw codec: the bytes are the view): the card stands on the hash the box gave. The bytes travel
            // once, into a host temp file hashed on the host, and replace the host file only when they are exactly what was approved.
            rt::fs::mkdir(&path::dirname(&target), MkdirOptions::RECURSIVE.mode(0o700)).await?;
            let options = BoxReadFileOptions { length: Some(MAX_SYNC_FILE_BYTES + 1), ..Default::default() };
            let stream = connection.read_file(&box_path_of(&**connection, path)?, options).await?;
            let check = |written: &super::host_fs::HostWritten| (written.sha256 != *bh).then(|| "the box sent other bytes than the approved ones".to_owned());
            write_host_stream_atomic(&target, stream.into(), mode, HostWriteOptions { max_bytes: MAX_SYNC_FILE_BYTES, check: Some(&check) }).await?;
            baseline.borrow_mut().insert(path.to_owned(), baseline_entry(bh, seen.box_size, seen.box_mtime_ms));
            return Ok(());
        }
        let Some(box_bytes) = &seen.box_bytes else { return Ok(()) };
        let codec = sync_codec(root.rule.codec(&seen.rel));
        let next = codec.to_host(box_bytes, seen.host_bytes.as_ref(), ctx)?;
        write_host_file_atomic(&target, next.clone(), mode).await?;
        if codec.host_view(&next, ctx)?.is_some_and(|view| sha256(view) == *bh) {
            baseline.borrow_mut().insert(path.to_owned(), baseline_entry(bh, seen.box_size, seen.box_mtime_ms));
        }
        Ok(())
    }

    /// Put the host's version of one file back into the box (or delete the box's added file).
    async fn revert_box(
        &self,
        connection: &Connection,
        root: &SyncRoot,
        path: &str,
        seen: &Observed,
        baseline: &SharedBaselines,
        ctx: &CodecContext,
    ) -> Result<()> {
        let (Some(host_file), Some(hh)) = (&seen.host_file, &seen.hh) else {
            remove_box_path(&**connection, path, false).await?;
            baseline.borrow_mut().shift_remove(path);
            // A denied new skill leaves no empty dir behind (dirs the host has stay).
            self.prune_empty_box_dirs(connection, root, &[path.to_owned()], &IndexSet::new()).await;
            return Ok(());
        };
        self.push_to_box(connection, root, path, host_file, hh, baseline, ctx).await
    }

    async fn publish(&self) -> Result<()> {
        if let Some(publish) = &self.options.publish {
            publish(&BoxConfigChangesResponse { changes: self.list_changes().await? });
        }
        Ok(())
    }
}
#[async_trait(?Send)]
impl BoxConfigSync for BoxConfigSyncService {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: AbortSignal, options: BoxEnsureSyncedOptions) -> Result<()> {
        let roots = self.resolve_roots(scope)?;
        let connection = self.require_connection(box_id)?;
        let runtime = self.runtime(box_id);
        runtime.roots.borrow_mut().extend(roots.iter().map(|root| (root.key.clone(), root.clone())));
        let (me, queued) = (self.me(), runtime.clone());
        self.enqueue(&runtime, async move {
            me.store.load().await?;
            let paths = roots.iter().map(|root| box_path_of(&*connection, &root.root)).collect::<Result<Vec<_>>>()?;
            connection.request(box_methods::AgentEnsurePaths, BoxAgentEnsurePathsParams { paths }, aborting(Some(&signal))).await?;
            me.ensure_hook_script(&connection).await?;
            let options = PassOptions { mode: PassMode::Full, signal: Some(signal), on_progress: options.on_progress };
            me.pass_all(&queued, &connection, &roots, &options).await
        })
        .await
    }
    fn watch(&self, box_id: &str, scope: &BoxSyncScope) -> Result<Subscription> {
        let roots = self.resolve_roots(scope)?;
        let runtime = self.runtime(box_id);
        let mut keys: Vec<&str> = roots.iter().map(|root| root.key.as_str()).collect();
        rt::sort::sort(&mut keys);
        let key = keys.join("\n");
        let entry = runtime.scopes.borrow_mut().entry(key.clone()).or_insert_with(|| Rc::new(WatchedScope { roots: roots.clone(), refs: Cell::new(0) })).clone();
        entry.refs.set(entry.refs.get() + 1);
        runtime.roots.borrow_mut().extend(roots.iter().map(|root| (root.key.clone(), root.clone())));
        let was_bound = runtime.connection.borrow().is_some();
        self.attach(&runtime);
        let bound = runtime.connection.borrow().clone();
        if let Some(bound) = bound.filter(|bound| was_bound && bound.connected()) {
            self.start_watching(&runtime, bound, Some(roots));
        }
        let (me, released) = (self.me(), Cell::new(false));
        Ok(Subscription::new(move || {
            if released.replace(true) {
                return;
            }
            entry.refs.set(entry.refs.get() - 1);
            if entry.refs.get() > 0 {
                return;
            }
            runtime.scopes.borrow_mut().shift_remove(&key);
            if runtime.scopes.borrow().is_empty() {
                me.detach(&runtime);
            } else {
                let (service, refreshed) = (me.clone(), runtime.clone());
                me.enqueue(&runtime, async move {
                    service.refresh_watches(&refreshed).await;
                    Ok(())
                })
                .detach();
            }
        }))
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str) -> Result<()> {
        let runtime = self.runtime(box_id);
        runtime.running.borrow_mut().shift_remove(thread_id);
        // Not connected: collected changes stay; the reconnect pass and the idle flush pick them up.
        let Some(connection) = self.options.hub.get(box_id).filter(|connection| connection.connected()) else { return Ok(()) };
        let (me, queued, thread_id) = (self.me(), runtime.clone(), thread_id.to_owned());
        self.enqueue(&runtime, async move {
            me.store.load().await?;
            let two_way: Vec<Rc<SyncRoot>> = queued.roots.borrow().values().filter(|root| root.rule.two_way).cloned().collect();
            me.pass_all(&queued, &connection, &two_way, &PassOptions { mode: PassMode::Full, signal: None, on_progress: None }).await?;
            me.flush(&queued, &connection, Some(thread_id)).await
        })
        .await
    }
    fn turn_started(&self, box_id: &str, thread_id: &str) -> Result<()> {
        let runtime = self.runtime(box_id);
        runtime.running.borrow_mut().insert(thread_id.to_owned(), self.now_ms());
        Self::clear_flush_timer(&runtime);
        Ok(())
    }
}

#[cfg(test)]
#[path = "config_sync_test.rs"]
mod config_sync_test;
