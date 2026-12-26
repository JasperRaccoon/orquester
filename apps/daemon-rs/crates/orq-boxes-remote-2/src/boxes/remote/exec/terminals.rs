//! Port of apps/daemon/src/boxes/remote/exec/terminals.ts
//!
//! Terminals in boxes. A terminal tab of a box project, or any tab created with `CreateSessionRequest.boxId` (a temporary box's
//! "Watch" terminal), opens a shell IN THE BOX. Only the PTY source moves: the session is an ordinary `SessionSummary` in the
//! daemon's one session list, and the multiplexed terminal WebSocket protocol to the UI is unchanged (input → the box process's
//! stdin, resize → `BoxProcess::resize`, output → the same "output" events and scrollback).
//!
//! - The shell is a DETACHED `orq-agent` process whose procId is the session id, so a daemon restart or a dropped link leaves it
//!   running. Inside the box it is `tmux new-session -A -s orq-<id>` on a private tmux server when the box has tmux (the shell then
//!   also survives an `orq-agent` restart: a new client attaches to the same tmux session), else the box user's login shell.
//! - `sessions.json` records the tab with its `boxId` (through the host manager's index contributor: it stays the file's only
//!   writer). On boot the record is adopted and, once the box is connected, reattached with `attach(proc_id, offset)`: from the last
//!   byte seen when the daemon kept running across a link drop, or from the start of the box's ring buffer after a restart
//!   (rebuilding the hot scrollback).
//! - Plain shells only. Terminal agents, IDEs and other registry launches are refused for boxes (their account env, hooks and host
//!   binaries do not apply there; agent chats run in the box through the agent host instead).
//! - Env: the box's own, plus the tooling plugins' contribution for the box (git uses the box user's config and `orq-agent`'s
//!   `SSH_AUTH_SOCK`). Never the host's env and never the host's NODE_OPTIONS preload.
//!
//! [`BoxAwareSessionManager`] routes the `ISessionManager` surface between the host backend (tmux or direct PTY, untouched) and
//! [`BoxTerminalManager`].
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{AgentEventRequest, BoxSysInfo, CreateSessionRequest, RegistryEntry, SessionActivity, SessionSummary};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxProcess, BoxRegistry, BoxToolingProvisioner};
use orq_config_3::config_pkg::SessionRecord;
use orq_root_6::ansi_activity::ActivityTracker;
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionIndexContributor, SessionLifecycle, SessionRegistry};
use orq_root_6::terminal_history::TerminalOutputRing;
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The private tmux server box terminals use (`tmux -L`), apart from the box user's own.
pub const BOX_TMUX_SERVER: &str = "orquester";

/// One terminal. Identity (`Rc::ptr_eq`) is what TS's `===` compares.
struct BoxTerminal {
    id: String,
    box_id: String,
    /// Its `box_id` is always set.
    summary: RefCell<SessionSummary>,
    proc: RefCell<Option<Rc<dyn BoxProcess>>>,
    /// Bytes of output consumed so far (the attach offset).
    offset: Cell<i64>,
    /// Whether `offset` is trustworthy (false after a daemon restart, until the first reattach).
    offset_known: Cell<bool>,
    /// Hot replay ring, as for host sessions.
    buffer: RefCell<TerminalOutputRing>,
    tracker: Rc<ActivityTracker>,
    output: Emitter<String>,
    exit: Emitter<i64>,
    reattaching: Cell<bool>,
    recoveries: Cell<u32>,
}

/// `logger.warn(message, meta)`.
pub type BoxTerminalsWarn = Rc<dyn Fn(&str, &Map<String, Value>)>;

/// The constructor argument of [`BoxTerminalManager`]: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxTerminalDeps {
    /// `get`, `locate` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// `contribution` is used.
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    /// Where terminals closed while their box was away are remembered until their shells are ended (`box_pending_terminal_kills_path`),
    /// so a daemon restart in between still ends them. `None`: kept in memory only.
    pub pending_kills_file: Option<String>,
    pub logger: Option<BoxTerminalsWarn>,
}
impl BoxTerminalDeps {
    /// The required ones; every other field is `None`.
    pub fn new(registry: Rc<dyn BoxRegistry>, hub: Rc<dyn BoxHub>) -> Self {
        Self { registry, hub, tooling: None, pending_kills_file: None, logger: None }
    }
}

/// Options of [`box_shell_command`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxShellOptions {
    pub id: String,
    /// A box path.
    pub cwd: String,
    pub cols: i64,
    pub rows: i64,
    pub env: IndexMap<String, String>,
}

/// What [`box_shell_command`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxShellCommand {
    pub command: String,
    pub args: Vec<String>,
}

/// argv of a terminal's process in the box (`sys`: the connection's).
pub fn box_shell_command(sys: &BoxSysInfo, options: &BoxShellOptions) -> BoxShellCommand {
    todo!()
}

/// Owns every terminal whose shell runs in a box.
pub struct BoxTerminalManager {
    /// Emits created, exited, updated, closed, activity and output like the host backends.
    pub lifecycle: SessionLifecycle,
    deps: BoxTerminalDeps,
    sessions: RefCell<IndexMap<String, Rc<BoxTerminal>>>,
    /// Terminals closed while their box was away (boxId → procIds): their processes are ended on reconnect, and forgotten only once
    /// that succeeded (or the box is destroyed). Persisted to `deps.pending_kills_file`.
    closed_away: RefCell<IndexMap<String, IndexSet<String>>>,
    /// procIds being ended right now (a reconnect while one runs does not start a second).
    ending: RefCell<IndexSet<String>>,
    /// The writes of `pending_kills_file`, in order.
    save_queue: RefCell<Promise<()>>,
    persist: RefCell<Rc<dyn Fn()>>,
    shutting_down: Cell<bool>,
    /// The listeners hold a `Weak` of this.
    unsubscribe: RefCell<Vec<Subscription>>,
}
impl BoxTerminalManager {
    /// Reads the pending kills (blocking) and starts listening to the hub and the registry. Shells owed an end from before a restart,
    /// in boxes already connected, are ended now.
    pub fn new(deps: BoxTerminalDeps) -> Rc<Self> {
        todo!()
    }
    /// Pending kills, for tests and status: box id → procIds.
    pub fn pending_kills(&self) -> IndexMap<String, Vec<String>> {
        self.closed_away.borrow().iter().map(|(box_id, proc_ids)| (box_id.clone(), proc_ids.iter().cloned().collect())).collect()
    }
    /// Resolves once every pending-kills write queued so far is on disk (tests, shutdown).
    pub fn pending_kills_saved(&self) -> Promise<()> {
        self.save_queue.borrow().clone()
    }
    /// The host manager's immediate index write (it owns `sessions.json`).
    pub fn set_persist(&self, persist: Rc<dyn Fn()>) {
        self.persist.replace(persist);
    }
    /// Stop listening to the hub and registry (tests, teardown).
    pub fn dispose(&self) {
        let subscriptions = self.unsubscribe.take();
        subscriptions.iter().for_each(Subscription::off);
    }
    pub fn has(&self, id: &str) -> bool {
        self.sessions.borrow().contains_key(id)
    }
    /// The box a create request targets: its explicit `boxId`, else its project's box; `None` = this host.
    pub fn target_box(&self, req: &CreateSessionRequest) -> Option<String> {
        todo!()
    }
    /// Open a shell in the box. `entry`: the request's registry entry, `None` when there is none. Every failure is a `SessionError`.
    pub async fn create(self: &Rc<Self>, req: &CreateSessionRequest, entry: Option<&RegistryEntry>, order: i64, box_id: &str) -> Result<SessionSummary> {
        todo!()
    }
    /// Every box terminal, or a project's.
    pub fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        todo!()
    }
    pub fn get(&self, id: &str) -> Option<SessionSummary> {
        todo!()
    }
    /// Durable scrollback: the in-box tmux pane when there is one, else the hot ring. "" for an unknown id.
    pub async fn scrollback(&self, id: &str) -> String {
        todo!()
    }
    /// The hot ring; "" for an unknown id.
    pub fn buffer(&self, id: &str) -> String {
        todo!()
    }
    pub fn activity(&self, id: &str) -> Option<SessionActivity> {
        todo!()
    }
    pub fn input(&self, id: &str, data: &str) {
        todo!()
    }
    pub fn resize(&self, id: &str, cols: i64, rows: i64) {
        todo!()
    }
    /// `fallback`: the title when `title` is blank.
    pub fn rename(&self, id: &str, title: &str, fallback: &str) -> Option<SessionSummary> {
        todo!()
    }
    /// Apply the tab order of the ids this manager owns; true when one moved.
    pub fn reorder(&self, project_path: &str, ids: &[String]) -> bool {
        todo!()
    }
    /// Drop the tab and end its shell in the background (owed when the box is away). False for an unknown id.
    pub fn close(self: &Rc<Self>, id: &str) -> bool {
        todo!()
    }
    pub fn close_by_project_prefix(self: &Rc<Self>, prefix: &str) {
        todo!()
    }
    /// Does nothing for an unknown id.
    pub fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        todo!()
    }
    /// Daemon shutdown: leave every shell running in its box (the next boot reattaches).
    pub fn shutdown(&self) {
        todo!()
    }
    pub fn close_all(self: &Rc<Self>) {
        todo!()
    }
    /// `sessions.json` records of the running box terminals.
    pub fn records(&self) -> Vec<SessionRecord> {
        todo!()
    }
    /// Take over the box terminals read from `sessions.json` on boot; reattach the connected ones.
    pub fn adopt(self: &Rc<Self>, records: &[SessionRecord]) {
        todo!()
    }
    /// This manager's share of `sessions.json`, for [`compose_index_contributors`].
    pub fn index_contributor(self: &Rc<Self>) -> Rc<dyn SessionIndexContributor> {
        Rc::new(BoxIndexContributor(self.clone()))
    }
}

struct BoxIndexContributor(Rc<BoxTerminalManager>);
impl SessionIndexContributor for BoxIndexContributor {
    fn records(&self) -> Result<Vec<SessionRecord>> {
        Ok(self.0.records())
    }
    fn adopt(&self, records: &[SessionRecord]) {
        self.0.adopt(records);
    }
    fn owns(&self, record: &SessionRecord) -> bool {
        record.box_id.as_deref().is_some_and(|box_id| !box_id.is_empty())
    }
}

struct ComposedIndexContributors(Vec<Rc<dyn SessionIndexContributor>>);
impl SessionIndexContributor for ComposedIndexContributors {
    fn records(&self) -> Result<Vec<SessionRecord>> {
        let mut records = Vec::new();
        for contributor in &self.0 {
            records.extend(contributor.records()?);
        }
        Ok(records)
    }
    fn adopt(&self, records: &[SessionRecord]) {
        for contributor in &self.0 {
            let own: Vec<SessionRecord> = records.iter().filter(|record| contributor.owns(record)).cloned().collect();
            if !own.is_empty() {
                contributor.adopt(&own);
            }
        }
    }
    fn owns(&self, record: &SessionRecord) -> bool {
        self.0.iter().any(|contributor| contributor.owns(record))
    }
    fn pending_thread_deletes(&self) -> Vec<String> {
        self.0.iter().flat_map(|contributor| contributor.pending_thread_deletes()).collect()
    }
    fn adopt_pending_thread_deletes(&self, ids: &[String]) {
        for contributor in &self.0 {
            contributor.adopt_pending_thread_deletes(ids);
        }
    }
}

/// Several contributors to `sessions.json` as one (the host manager takes a single one): records concatenated, each adopting the
/// records it owns, the pending-delete side table handed to those that keep one.
pub fn compose_index_contributors(contributors: Vec<Rc<dyn SessionIndexContributor>>) -> Rc<dyn SessionIndexContributor> {
    Rc::new(ComposedIndexContributors(contributors))
}

/// One `ISessionManager` over the host backend and the box terminals. Every surface keeps reading one session list; a create goes to
/// the box when the request names one or its project lives in one, else to the host backend, which stays the only writer of
/// `sessions.json` (the box terminals reach it through [`BoxTerminalManager::index_contributor`]).
pub struct BoxAwareSessionManager {
    lifecycle: SessionLifecycle,
    host: Rc<dyn ISessionManager>,
    box_: Rc<BoxTerminalManager>,
    entries: Rc<dyn SessionRegistry>,
}
impl BoxAwareSessionManager {
    /// Re-emits both backends' lifecycle events, and hands the host's index write to `box_`.
    pub fn new(host: Rc<dyn ISessionManager>, box_: Rc<BoxTerminalManager>, entries: Rc<dyn SessionRegistry>) -> Rc<Self> {
        todo!()
    }
}
#[async_trait(?Send)]
impl ISessionManager for BoxAwareSessionManager {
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
        self.box_.get(id).or_else(|| self.host.get(id))
    }
    async fn scrollback(&self, id: &str) -> String {
        if self.box_.has(id) { self.box_.scrollback(id).await } else { self.host.scrollback(id).await }
    }
    fn buffer(&self, id: &str) -> String {
        if self.box_.has(id) { self.box_.buffer(id) } else { self.host.buffer(id) }
    }
    fn activity(&self, id: &str) -> Option<SessionActivity> {
        if self.box_.has(id) { self.box_.activity(id) } else { self.host.activity(id) }
    }
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        // A box terminal is a plain shell: no managed hooks report for it.
        !self.box_.has(id) && self.host.agent_event(id, req)
    }
    fn input(&self, id: &str, data: &str) {
        if self.box_.has(id) { self.box_.input(id, data) } else { self.host.input(id, data) }
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        if self.box_.has(id) { self.box_.resize(id, cols, rows) } else { self.host.resize(id, cols, rows) }
    }
    /// A box terminal's resize crosses the link and can't be observed here; the host's can.
    async fn settle_resize(&self, id: &str, signal: Option<AbortSignal>) {
        if !self.box_.has(id) {
            self.host.settle_resize(id, signal).await;
        }
    }
    fn rename(&self, id: &str, title: &str, opts: RenameSessionOptions) -> Option<SessionSummary> {
        todo!()
    }
    fn reorder(&self, project_path: &str, ids: &[String]) {
        self.box_.reorder(project_path, ids);
        self.host.reorder(project_path, ids);
    }
    fn close(&self, id: &str) -> bool {
        if self.box_.has(id) { self.box_.close(id) } else { self.host.close(id) }
    }
    fn close_by_project_prefix(&self, prefix: &str) {
        self.box_.close_by_project_prefix(prefix);
        self.host.close_by_project_prefix(prefix);
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        if self.box_.has(id) { self.box_.subscribe(id, on_output, on_exit) } else { self.host.subscribe(id, on_output, on_exit) }
    }
    fn shutdown(&self) {
        self.box_.shutdown();
        self.host.shutdown();
    }
    fn close_all(&self) {
        self.box_.close_all();
        self.host.close_all();
    }
    /// Box records come back through the host's reattach (the composed index contributor).
    async fn reattach(&self) -> Result<()> {
        self.host.reattach().await
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        // Box terminals are plain shells: they hold no account (and box sessions never refresh).
        self.host.live_account_ids()
    }
    fn persist_index_now(&self) {
        self.host.persist_index_now();
    }
}
