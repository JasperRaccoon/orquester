//! Port of apps/daemon/src/sessions.ts
use crate::ansi_activity::{ActivityCause, ActivityTracker};
use crate::registry::RegistryService;
use crate::terminal_history::TerminalOutputRing;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{AgentEventRequest, CreateSessionRequest, RegistryEntry, RegistryKind, SessionActivity, SessionSummary};
use orq_config_3::config_pkg::{SessionRecord, SessionsConfig};
use orq_root_5::tmux::{CaptureOptions, NewSessionOptions, TerminalSize, Tmux};
use pty::IPty;
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::json::Map;
use rt::time::Timer;
use rt::{Env, ErrorClass, LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// What a session backend asks of the catalog; [`RegistryService`] is it.
pub trait SessionRegistry {
    /// A catalog entry with its `env`.
    fn get(&self, id: &str) -> Option<RegistryEntry>;
}
impl SessionRegistry for RegistryService {
    fn get(&self, id: &str) -> Option<RegistryEntry> {
        RegistryService::get(self, id)
    }
}

/// What [`SessionManager`] asks of tmux; [`Tmux`] is it, and tests fake it.
#[async_trait(?Send)]
pub trait SessionTmux {
    /// Create a detached session running the command.
    async fn new_session(&self, opts: NewSessionOptions) -> Result<()>;
    /// The argv (after `tmux`) of a streaming attach PTY.
    fn attach_args(&self, id: &str) -> Vec<String>;
    /// Visible + scrollback text of a session's pane ("" if gone), with its escapes.
    async fn capture_pane(&self, id: &str) -> String;
    /// Whether the session lives.
    async fn has_session(&self, id: &str) -> bool;
    /// The ids of the live sessions.
    async fn list_sessions(&self) -> Vec<String>;
    /// Each live session's window size.
    async fn window_sizes(&self) -> IndexMap<String, TerminalSize>;
    /// The sizes tmux has for a session's clients.
    async fn client_sizes(&self, id: &str) -> Vec<TerminalSize>;
    /// `window-size latest` on the server.
    async fn set_window_size_latest(&self);
    /// Remove `ORQUESTER_*` from the server's global environment.
    async fn scrub_global_secrets(&self);
    /// The value a new session inherits for `key`.
    async fn inherited_env_value(&self, key: &str) -> Option<String>;
    /// End a session.
    async fn kill_session(&self, id: &str);
}
#[async_trait(?Send)]
impl SessionTmux for Tmux {
    async fn new_session(&self, opts: NewSessionOptions) -> Result<()> {
        Tmux::new_session(self, opts).await
    }
    fn attach_args(&self, id: &str) -> Vec<String> {
        Tmux::attach_args(self, id)
    }
    async fn capture_pane(&self, id: &str) -> String {
        Tmux::capture_pane(self, id, CaptureOptions::default()).await
    }
    async fn has_session(&self, id: &str) -> bool {
        Tmux::has_session(self, id).await
    }
    async fn list_sessions(&self) -> Vec<String> {
        Tmux::list_sessions(self).await
    }
    async fn window_sizes(&self) -> IndexMap<String, TerminalSize> {
        Tmux::window_sizes(self).await
    }
    async fn client_sizes(&self, id: &str) -> Vec<TerminalSize> {
        Tmux::client_sizes(self, id).await
    }
    async fn set_window_size_latest(&self) {
        Tmux::set_window_size_latest(self).await;
    }
    async fn scrub_global_secrets(&self) {
        Tmux::scrub_global_secrets(self, None).await;
    }
    async fn inherited_env_value(&self, key: &str) -> Option<String> {
        Tmux::inherited_env_value(self, key).await
    }
    async fn kill_session(&self, id: &str) {
        Tmux::kill_session(self, id).await;
    }
}

/// A live or exited session; told apart by identity (its `Rc`).
struct Session {
    summary: RefCell<SessionSummary>,
    /// Streaming PTY: `tmux attach -t orq-<id>`, or the command itself. `None` once exited.
    pty: RefCell<Option<IPty>>,
    /// Hot replay ring (query traffic stripped). The direct backend's only scrollback; on tmux, the fallback once the pane is gone: the
    /// durable source there is capture-pane (survives daemon restarts), which this ring does not.
    buffer: RefCell<TerminalOutputRing>,
    tracker: Rc<ActivityTracker>,
    output: Emitter<String>,
    exit: Emitter<i64>,
    /// The session was closed.
    closed: Emitter<()>,
    /// A size the attach PTY was resized to that tmux has not been seen to apply yet (tmux backend); told apart by identity.
    pending_size: RefCell<Option<Rc<TerminalSize>>>,
}

/// How many times [`ISessionManager::settle_resize`] asks tmux before giving up. Each check runs after the session's next output, so a busy
/// session can't turn the wait into a burst of tmux calls.
const MAX_RESIZE_CHECKS: i64 = 20;

/// Why a session cannot be created. As in TS its `name` stays "Error".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionError {
    pub message: String,
}
impl SessionError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for SessionError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// The payload of "closed".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionClosed {
    pub id: String,
    /// The chat backend's: a fork's own rollback closed the tab, not a person. The daemon's business, never sent to a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back: Option<bool>,
}

/// The payload of "activity".
#[derive(Clone, Debug, PartialEq)]
pub struct SessionActivityChange {
    pub id: String,
    pub activity: SessionActivity,
    pub cause: ActivityCause,
    pub has_hook_source: bool,
    pub kind: RegistryKind,
}

/// The payload of "output".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionOutput {
    pub id: String,
    pub data: String,
}

/// `ISessionManager.lifecycle`: one emitter per event name. A clone is the same emitters.
#[derive(Clone, Default)]
pub struct SessionLifecycle {
    pub created: Emitter<SessionSummary>,
    pub exited: Emitter<SessionSummary>,
    pub updated: Emitter<SessionSummary>,
    pub closed: Emitter<SessionClosed>,
    pub activity: Emitter<SessionActivityChange>,
    pub output: Emitter<SessionOutput>,
}

/// The options of [`ISessionManager::rename`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenameSessionOptions {
    /// Marks a title the CLIENT auto-generated from the thread's first message rather than one the user typed. Only the chat backend cares:
    /// a seed stays replaceable by a provider retitle, a manual rename never is. PTY sessions ignore it.
    pub seed: bool,
}

/// The session backend contract the daemon talks to. Two implementations exist: [`SessionManager`] (tmux-backed, survives a daemon restart)
/// and [`LocalSessionManager`] (a direct PTY, used where tmux is unavailable). They are interchangeable from the daemon's point of view;
/// only persistence/reattach differs.
#[async_trait(?Send)]
pub trait ISessionManager {
    /// The backend's events.
    fn lifecycle(&self) -> &SessionLifecycle;
    /// Launch a session; a refusal is a [`SessionError`].
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary>;
    /// The sessions of a project, or all of them, in tab order.
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary>;
    fn get(&self, id: &str) -> Option<SessionSummary>;
    /// Durable (tmux) or hot-ring (local) scrollback for a (re)connecting client.
    async fn scrollback(&self, id: &str) -> String;
    /// Synchronous hot-ring snapshot (kept for callers that can't await).
    fn buffer(&self, id: &str) -> String;
    fn activity(&self, id: &str) -> Option<SessionActivity>;
    /// Apply a managed-hook event to a session's tracker. False = unknown session.
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool;
    /// Type into the terminal.
    fn input(&self, id: &str, data: &str);
    fn resize(&self, id: &str, cols: i64, rows: i64);
    /// Resolves once the backend has applied the session's latest resize, so a snapshot taken next is at that size; at once when there is
    /// nothing to wait for, and early on `signal`. Optional in TS: the default is a backend whose resize applies synchronously (a direct
    /// PTY) or can't be observed.
    async fn settle_resize(&self, _id: &str, _signal: Option<AbortSignal>) {}
    /// Rename a session's tab; an empty title reverts to the registry default name.
    fn rename(&self, id: &str, title: &str, opts: RenameSessionOptions) -> Option<SessionSummary>;
    /// Reassign per-project tab order from an ordered id list (unknown ids ignored).
    fn reorder(&self, project_path: &str, ids: &[String]);
    /// Kill (if running) and forget a session. Returns false if unknown.
    fn close(&self, id: &str) -> bool;
    /// Close every session whose project is `prefix` (exact) or under it (`prefix` + separator).
    fn close_by_project_prefix(&self, prefix: &str);
    /// Stream a session's output/exit to one client until the subscription's `off()`.
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription;
    /// Daemon shutdown: detach (tmux) or terminate (local) without forgetting state.
    fn shutdown(&self);
    /// Kill everything (sessions included). Test/teardown helper.
    fn close_all(&self);
    /// Reattach to surviving sessions on boot (the local backend only hands the contributor its records back). A
    /// [`SessionsIndexUnreadableError`] when the tab records did not load.
    async fn reattach(&self) -> Result<()>;
    /// Account ids currently in use by a running session (for the idle-account refresher).
    fn live_account_ids(&self) -> IndexSet<String>;
    /// Ask for an immediate write of the reattach index. Exists because a second owner of the same file (the agent-chat tabs) contributes
    /// records through [`SessionManagerOptions::index_contributor`] and must be able to make a change durable without becoming a second
    /// writer.
    fn persist_index_now(&self);
}

/// A second source of `sessions.json` records sharing this manager's index file (chat tabs are records in the same file). The manager stays
/// the ONLY writer (two atomic writers would race each other's rename) and hands the contributor the records it read on boot.
pub trait SessionIndexContributor {
    /// Records to persist alongside the PTY sessions. An error is logged and the write goes on without them (tmux) or is skipped (local).
    fn records(&self) -> Result<Vec<SessionRecord>>;
    /// The contributor's own records as read from the index, on boot.
    fn adopt(&self, records: &[SessionRecord]);
    /// True when this id belongs to the contributor (so reattach skips it).
    fn owns(&self, record: &SessionRecord) -> bool;
    /// Side-table the contributor keeps in the same file: agent-chat threads whose tab is closed but whose host-side delete is not
    /// acknowledged yet. Persisted here because the retry must survive a daemon restart. Optional in TS.
    fn pending_thread_deletes(&self) -> Vec<String> {
        Vec::new()
    }
    /// The side-table as read on boot. Optional in TS.
    fn adopt_pending_thread_deletes(&self, _ids: &[String]) {}
}

/// What [`ResolveSessionExtraEnv`] is told besides the entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionExtraEnvContext {
    /// The account the request names.
    pub account_id: Option<String>,
}

/// What a launch's account adds to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionExtraEnv {
    pub env: Env,
    pub unset: Vec<String>,
    /// The EFFECTIVE account the session runs under.
    pub account_id: Option<String>,
}

/// Consulted at session-create time for extra env vars. `None` leaves the launch alone; an error rejects the create (as a [`SessionError`]).
pub type ResolveSessionExtraEnv = Rc<dyn Fn(RegistryEntry, SessionExtraEnvContext) -> LocalBoxFuture<'static, Result<Option<SessionExtraEnv>>>>;

/// Awaited before the agent process spawns, with the entry and the launch env, so managed hooks are on disk when the agent reads its config
/// on startup. An error is ignored.
pub type OnAgentLaunch = Rc<dyn Fn(RegistryEntry, Env) -> LocalBoxFuture<'static, Result<()>>>;

/// The optional parts of a session backend.
#[derive(Clone, Default)]
pub struct SessionManagerOptions {
    pub resolve_extra_env: Option<ResolveSessionExtraEnv>,
    /// Absolute path to the daemon's unix socket, injected into agent sessions for hook delivery.
    pub daemon_sock_path: Option<String>,
    pub on_agent_launch: Option<OnAgentLaunch>,
    /// Tabs sharing `sessions.json`. Their records are merged into every write and handed back on boot; the manager never interprets them.
    pub index_contributor: Option<Rc<dyn SessionIndexContributor>>,
}

/// Pick the session backend for this host: the tmux-backed manager only when a `tmux` binary is on PATH AND it is >= 3.2, else the direct
/// PTY backend. The version gate matters: the tmux backend needs `new-session -e KEY=VAL` and `window-size latest` (both 3.2+), so on an
/// older tmux every create would fail on the unknown `-e` flag and all terminals would be unusable.
pub fn create_session_manager(registry: Rc<dyn SessionRegistry>, tmux: Rc<dyn SessionTmux>, index_path: &str, options: SessionManagerOptions) -> Rc<dyn ISessionManager> {
    todo!()
}

/// CLI args that resume `conversation_id` with this agent; empty when it cannot be (no resume flag, or an id no agent writes).
///
/// Ids come from the agents' own history dirs (uuids, or a filename stem), so anything outside that shape is a client bug or an attack and
/// is dropped rather than launched. An id can never arrive at the agent as a flag, nor walk out of its history dir. A value that is not a
/// string on the wire is absent here.
pub fn resume_launch_args(entry: &RegistryEntry, conversation_id: Option<&str>) -> Vec<String> {
    todo!()
}

/// A command and its arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchCommand {
    pub bin: String,
    pub args: Vec<String>,
}

/// The answer of [`write_addon_env_launch_script`]: what to run instead, and what to remove once it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AddonEnvLaunch {
    pub bin: String,
    pub args: Vec<String>,
    /// The script's temp dir; `None` when none was needed.
    dir: Option<String>,
}
impl AddonEnvLaunch {
    /// Remove the script, if the launch did not do so itself.
    pub async fn cleanup(&self) -> Result<()> {
        todo!()
    }
}

/// Wrap `launch` in a private one-shot script that applies `env` and `unset` and removes itself: addon env may hold launch credentials,
/// which must not show in an argv. With nothing to apply, `launch` as it is.
pub async fn write_addon_env_launch_script(launch: LaunchCommand, env: &Env, unset: &[String]) -> Result<AddonEnvLaunch> {
    todo!()
}

/// Owns every live session. Each session's command runs inside a DEDICATED tmux server (fixed socket); the daemon talks to it through a thin
/// `tmux attach` PTY. Because the command lives in tmux (not as a child of the daemon), it survives a daemon restart: on boot we reconcile
/// live tmux sessions against sessions.json and re-create the attach PTYs. Open sessions for a project are its tabs.
pub struct SessionManager {
    /// For the PTY listeners, the index writes and the timers.
    me: Weak<SessionManager>,
    registry: Rc<dyn SessionRegistry>,
    tmux: Rc<dyn SessionTmux>,
    /// `<appdir>/daemon/sessions.json`: the reattach index.
    index_path: String,
    options: SessionManagerOptions,
    lifecycle: SessionLifecycle,
    sessions: RefCell<IndexMap<String, Rc<Session>>>,
    /// What `sessions.json` held that this build cannot read, written back as found.
    index_preserved: RefCell<SessionsIndexPreserved>,
    /// Why `sessions.json` may not be written this run (it could not be read), or `None`.
    index_blocked: Cell<Option<&'static str>>,
    /// Coalesces resize-driven index writes (≤ one per second) so the latest size persists.
    persist_timer: RefCell<Option<Timer>>,
}
impl SessionManager {
    /// No sessions until [`ISessionManager::reattach`] or a create.
    pub fn new(registry: Rc<dyn SessionRegistry>, tmux: Rc<dyn SessionTmux>, index_path: impl Into<String>, options: SessionManagerOptions) -> Rc<Self> {
        let index_path = index_path.into();
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            registry,
            tmux,
            index_path,
            options,
            lifecycle: SessionLifecycle::default(),
            sessions: RefCell::default(),
            index_preserved: RefCell::default(),
            index_blocked: Cell::new(None),
            persist_timer: RefCell::new(None),
        })
    }
}
#[async_trait(?Send)]
impl ISessionManager for SessionManager {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        todo!()
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        todo!()
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        todo!()
    }
    async fn scrollback(&self, id: &str) -> String {
        todo!()
    }
    fn buffer(&self, id: &str) -> String {
        todo!()
    }
    fn activity(&self, id: &str) -> Option<SessionActivity> {
        todo!()
    }
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        todo!()
    }
    fn input(&self, id: &str, data: &str) {
        todo!()
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        todo!()
    }
    /// The attach PTY's ioctl only signals the tmux client, which tells the server, which resizes the pane and redraws the client. So check
    /// the client's size in tmux now and again after each output chunk (that redraw is output), never on a timer.
    async fn settle_resize(&self, id: &str, signal: Option<AbortSignal>) {
        todo!()
    }
    fn rename(&self, id: &str, title: &str, _opts: RenameSessionOptions) -> Option<SessionSummary> {
        todo!()
    }
    fn reorder(&self, project_path: &str, ids: &[String]) {
        todo!()
    }
    fn close(&self, id: &str) -> bool {
        todo!()
    }
    fn close_by_project_prefix(&self, prefix: &str) {
        todo!()
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        todo!()
    }
    fn shutdown(&self) {
        todo!()
    }
    fn close_all(&self) {
        todo!()
    }
    /// Reconciles live `orq-*` sessions against the on-disk index:
    /// - in index AND alive: re-create the attach PTY (resume the tab)
    /// - in index NOT alive: drop (its command exited while we were down)
    /// - alive NOT in index: reap the orphan (default cleanup policy)
    ///
    /// If the index could not be read (corrupt/unreadable, not merely absent) we have no trustworthy "known" set, so the orphan-reap pass is
    /// SKIPPED entirely: a single bad sessions.json must never destroy every persisted session.
    async fn reattach(&self) -> Result<()> {
        todo!()
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        todo!()
    }
    fn persist_index_now(&self) {
        todo!()
    }
}

/// Await every in-flight index write (optionally for one path). The drain seam tests wait on instead of sleeping: `persist_index_now()` is
/// fire-and-forget, so without it a teardown can race a temp file into existence.
pub async fn drain_session_index_writes(index_path: Option<&str>) {
    todo!()
}

/// Direct PTY backend used where tmux is unavailable. Each session's command is a CHILD of the daemon process, so, unlike
/// [`SessionManager`], these sessions do NOT survive a daemon restart. Scrollback comes from the in-memory ring.
pub struct LocalSessionManager {
    /// For the PTY listeners.
    me: Weak<LocalSessionManager>,
    registry: Rc<dyn SessionRegistry>,
    options: SessionManagerOptions,
    /// `<appdir>/daemon/sessions.json`. Direct PTYs cannot survive a restart, so this backend persists NOTHING of its own, but agent-chat
    /// tabs are host-owned, not PTY-owned, and their records must still be written and re-read here or a chat tab would vanish on every
    /// restart of a tmux-less host.
    index_path: Option<String>,
    lifecycle: SessionLifecycle,
    sessions: RefCell<IndexMap<String, Rc<Session>>>,
    /// What `sessions.json` held that this build cannot read, written back as found.
    index_preserved: RefCell<SessionsIndexPreserved>,
    /// Why `sessions.json` may not be written this run (it could not be read), or `None`.
    index_blocked: Cell<Option<&'static str>>,
}
impl LocalSessionManager {
    /// No sessions yet. Without an `index_path` nothing is persisted.
    pub fn new(registry: Rc<dyn SessionRegistry>, options: SessionManagerOptions, index_path: Option<String>) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            registry,
            options,
            index_path,
            lifecycle: SessionLifecycle::default(),
            sessions: RefCell::default(),
            index_preserved: RefCell::default(),
            index_blocked: Cell::new(None),
        })
    }
}
#[async_trait(?Send)]
impl ISessionManager for LocalSessionManager {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        todo!()
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        todo!()
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        todo!()
    }
    /// No durable store here; the hot in-memory ring is the only scrollback.
    async fn scrollback(&self, id: &str) -> String {
        self.buffer(id)
    }
    fn buffer(&self, id: &str) -> String {
        todo!()
    }
    fn activity(&self, id: &str) -> Option<SessionActivity> {
        todo!()
    }
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        todo!()
    }
    fn input(&self, id: &str, data: &str) {
        todo!()
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        todo!()
    }
    fn rename(&self, id: &str, title: &str, _opts: RenameSessionOptions) -> Option<SessionSummary> {
        todo!()
    }
    fn reorder(&self, project_path: &str, ids: &[String]) {
        todo!()
    }
    fn close(&self, id: &str) -> bool {
        todo!()
    }
    fn close_by_project_prefix(&self, prefix: &str) {
        todo!()
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        todo!()
    }
    /// These PTYs are children of the daemon, so they die with it regardless; kill them explicitly and forget so nothing is left headless.
    fn shutdown(&self) {
        self.close_all();
    }
    fn close_all(&self) {
        todo!()
    }
    /// Nothing of this backend's to reattach, but the agent-chat tabs in the same index are handed back to their contributor.
    async fn reattach(&self) -> Result<()> {
        todo!()
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        todo!()
    }
    /// Persist ONLY the contributor's records: writing a direct PTY would make `reattach` resurrect a dead tab.
    fn persist_index_now(&self) {
        todo!()
    }
}

/// `reattach()` could not read the sessions index (unreadable or corrupt): the tab records are not loaded, so a tab missing from the list
/// may still exist. Callers must not treat a missing tab as a deleted thread this run (queued merges).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionsIndexUnreadableError;
impl ErrorClass for SessionsIndexUnreadableError {
    fn name(&self) -> Cow<'static, str> {
        "SessionsIndexUnreadableError".into()
    }
    fn message(&self) -> String {
        "The sessions index could not be read; the tab records are not loaded.".into()
    }
}

/// What `sessions.json` held beyond what this build reads: written back verbatim by every rewrite.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionsIndexPreserved {
    /// `sessions` entries this build's schema refuses (a newer build's shape), as found.
    pub rejected: Vec<Value>,
    /// Top-level keys other than `version`, `sessions` and `pendingThreadDeletes`, as found.
    pub extra: Map<String, Value>,
}

/// The answer of [`read_sessions_index`].
#[derive(Clone, Debug, PartialEq)]
pub struct SessionsIndexRead {
    pub loaded: bool,
    pub writable: bool,
    pub config: SessionsConfig,
    pub preserved: SessionsIndexPreserved,
}

/// Read `sessions.json` for a reattach, non-destructively (the tolerant-store rules the other daemon stores follow):
/// - missing: loaded, empty, writable;
/// - unreadable (permissions, I/O): NOT loaded and NOT writable for this run: the file may hold good records (the agent-chat tabs among
///   them), so nothing is written over it;
/// - corrupt (bad JSON, another version): moved aside to `sessions.json.corrupt-<stamp>` (kept to look at, never overwritten), NOT loaded,
///   writable from an empty index; if it cannot be moved, not writable;
/// - read: loaded, with the records this build refuses and unknown top-level keys preserved for every rewrite.
pub async fn read_sessions_index(index_path: &str) -> SessionsIndexRead {
    todo!()
}

/// The `sessions.json` key that keeps panes an unreadable index left without a record (see [`SessionManager`]'s reattach).
const UNCLAIMED_PANES_KEY: &str = "unclaimedPanes";
