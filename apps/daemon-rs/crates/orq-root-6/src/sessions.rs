//! Port of apps/daemon/src/sessions.ts
use crate::agent_status::classify_agent_event;
use crate::ansi_activity::{ActivityCause, ActivityTracker};
use crate::registry::RegistryService;
use crate::terminal_history::TerminalOutputRing;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_orchestration_1::registry_pkg::resume_args_for;
use orq_api_5::api_pkg::{AgentEventRequest, CreateSessionRequest, RegistryEntry, RegistryKind, SYSTEM_ACCOUNT_ID, SessionActivity, SessionStatus, SessionSummary};
use orq_config_3::config_pkg::{SESSION_RECORD_SCHEMA, SessionRecord, SessionsConfig, create_default_sessions_config, parse_sessions_config};
use orq_html_preview_1::plugins::session_env::{session_node_options, session_node_preload};
use orq_root_1::shell_quote::shell_word;
use orq_root_5::tmux::{
    NewSessionOptions, TerminalSize, Tmux, session_command_shell, session_env_base, session_env_command, session_path, tmux_available, tmux_version_ok,
};
use pty::{IPty, IPtyForkOptions};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::json::{self, Map};
use rt::promise::{Deferred, Promise};
use rt::time::{Timer, set_timeout};
use rt::{Env, Error, ErrorClass, LocalBoxFuture, Result, console, os, path, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
    /// A streaming attach PTY.
    fn spawn_attach(&self, id: &str, options: IPtyForkOptions) -> Result<IPty> {
        pty::spawn("tmux", &self.attach_args(id), options)
    }
    /// Visible + scrollback text of a session's pane ("" if gone), with its escapes.
    async fn capture_pane(&self, id: &str) -> String;
    /// Whether the session lives; an error when tmux cannot tell.
    async fn has_session(&self, id: &str) -> Result<bool>;
    /// The ids of the live sessions; an error when tmux cannot tell.
    async fn list_sessions(&self) -> Result<Vec<String>>;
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
    /// The environment a session was created with, or `None` when it cannot be read.
    async fn session_env(&self, id: &str) -> Option<Env>;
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
        Tmux::capture_pane(self, id).await
    }
    async fn has_session(&self, id: &str) -> Result<bool> {
        Tmux::has_session(self, id).await
    }
    async fn list_sessions(&self) -> Result<Vec<String>> {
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
        Tmux::scrub_global_secrets(self).await;
    }
    async fn inherited_env_value(&self, key: &str) -> Option<String> {
        Tmux::inherited_env_value(self, key).await
    }
    async fn session_env(&self, id: &str) -> Option<Env> {
        Tmux::session_env(self, id).await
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
    /// No attach PTY while the pane runs on (not spawned on boot, or its client ended): the next resize or input attaches one (tmux backend).
    attach_pending: Cell<bool>,
}

impl Session {
    fn id(&self) -> String {
        self.summary.borrow().id.clone()
    }
    fn is_running(&self) -> bool {
        self.summary.borrow().status == SessionStatus::Running
    }
    /// Boundary summary carrying live activity for a running session (never persisted). Exited sessions return the bare summary.
    fn with_activity(&self) -> SessionSummary {
        let mut summary = self.summary.borrow().clone();
        if summary.status == SessionStatus::Running {
            summary.activity = Some(self.tracker.snapshot());
        }
        summary
    }
    /// The attach client's or the command's terminal, if it has one.
    fn pty(&self) -> Option<IPty> {
        self.pty.borrow().clone()
    }
    /// Kill the PTY; the listeners are told by its exit.
    fn kill_pty(&self) {
        if let Some(pty) = self.pty() {
            pty.kill(None);
        }
    }
    /// The command ended: the status, the exit events, then the attention stamp.
    fn exited(&self, exit_code: i64, lifecycle: &SessionLifecycle) {
        {
            let mut summary = self.summary.borrow_mut();
            summary.status = SessionStatus::Exited;
            summary.exit_code = Some(exit_code);
        }
        self.pty.take();
        self.exit.emit(&exit_code);
        lifecycle.exited.emit(&self.with_activity());
        // A finished process needs the user's eyes: raise "finished" attention. AFTER the "exited" broadcast, because that summary carries no
        // activity and a client that resets its activity on exit must see the stamp arrive last.
        self.tracker.note_exit(None);
        self.tracker.dispose();
    }
    /// Its persisted record shape.
    fn record(&self) -> Value {
        let summary = self.summary.borrow();
        let mut record = json!({
            "id": summary.id,
            "title": summary.title,
            "order": summary.order,
            "projectPath": summary.project_path,
            "refId": summary.ref_id,
            "kind": summary.kind,
            "cwd": summary.cwd,
            "createdAt": summary.created_at,
            "cols": summary.cols,
            "rows": summary.rows,
        });
        if let Some(account_id) = &summary.account_id {
            record["accountId"] = json!(account_id);
        }
        record
    }
}

/// The live and exited sessions of a backend, by id: what both backends do alike.
#[derive(Default)]
struct Sessions(RefCell<IndexMap<String, Rc<Session>>>);
impl Sessions {
    /// Register a session whose activity goes to `lifecycle`.
    fn add(&self, summary: SessionSummary, pty: Option<IPty>, lifecycle: &SessionLifecycle) -> Rc<Session> {
        let (id, kind, lifecycle) = (summary.id.clone(), summary.kind, lifecycle.clone());
        let tracker = {
            let id = id.clone();
            ActivityTracker::new(Some(Rc::new(move |tracker: &ActivityTracker, activity, cause| {
                let has_hook_source = tracker.has_hook_source();
                lifecycle.activity.emit(&SessionActivityChange { id: id.clone(), activity, cause, has_hook_source, kind });
            })))
        };
        let session = Rc::new(Session {
            summary: RefCell::new(summary),
            pty: RefCell::new(pty),
            buffer: RefCell::new(TerminalOutputRing::new()),
            tracker,
            output: Emitter::new(),
            exit: Emitter::new(),
            closed: Emitter::new(),
            pending_size: RefCell::new(None),
            attach_pending: Cell::new(false),
        });
        self.0.borrow_mut().insert(id, session.clone());
        session
    }
    fn find(&self, id: &str) -> Option<Rc<Session>> {
        self.0.borrow().get(id).cloned()
    }
    fn all(&self) -> Vec<Rc<Session>> {
        self.0.borrow().values().cloned().collect()
    }
    fn remove(&self, id: &str) {
        self.0.borrow_mut().shift_remove(id);
    }
    /// Whether `session` is still the one its id names.
    fn is_current(&self, session: &Rc<Session>) -> bool {
        let id = session.id();
        self.0.borrow().get(&id).is_some_and(|current| Rc::ptr_eq(current, session))
    }
    /// The end of a project's tab strip.
    fn next_order(&self, project_path: &str) -> i64 {
        let of_project = |session: &Rc<Session>| {
            let summary = session.summary.borrow();
            (summary.project_path == project_path).then_some(summary.order)
        };
        self.0.borrow().values().filter_map(of_project).fold(-1, i64::max) + 1
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        let mut all: Vec<_> = self.all().iter().map(|session| session.with_activity()).collect();
        rt::sort::sort_by(&mut all, |a, b| a.order.cmp(&b.order).then_with(|| rt::intl::locale_compare(&a.created_at, &b.created_at)));
        if let Some(project_path) = project_path {
            all.retain(|summary| summary.project_path == project_path);
        }
        all
    }
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        let Some(session) = self.find(id).filter(|session| session.is_running()) else { return false };
        let class = classify_agent_event(req.source, &req.event, req.payload.as_ref());
        session.tracker.note_hook_source();
        if let Some(class) = class {
            session.tracker.apply_hook_event(class, None);
        }
        true
    }
    fn input(&self, id: &str, data: &str) {
        let Some(session) = self.find(id) else { return };
        session.tracker.note_input(Some(rt::time::now_ms()));
        if let Some(pty) = session.pty() {
            pty.write(data);
        }
    }
    /// The session whose PTY took the new size: none when it has none, or it is dead (command exited, its exit in flight).
    fn resize_pty(&self, id: &str, cols: i64, rows: i64) -> Option<Rc<Session>> {
        let session = self.find(id)?;
        let pty = session.pty().filter(|_| cols > 0 && rows > 0)?;
        pty.resize(cols, rows).ok()?;
        Some(session)
    }
    fn rename(&self, id: &str, title: &str, registry: &dyn SessionRegistry, lifecycle: &SessionLifecycle) -> Option<Rc<Session>> {
        let session = self.find(id)?;
        let ref_id = session.summary.borrow().ref_id.clone();
        let title = match str16::trim(title) {
            "" => registry.get(&ref_id).map_or(ref_id, |entry| entry.name),
            title => title.to_owned(),
        };
        session.summary.borrow_mut().title = title;
        lifecycle.updated.emit(&session.with_activity());
        Some(session)
    }
    /// Whether an order changed.
    fn reorder(&self, project_path: &str, ids: &[String], lifecycle: &SessionLifecycle) -> bool {
        let mut changed = false;
        for (index, id) in (0i64..).zip(ids) {
            let Some(session) = self.find(id) else { continue };
            {
                let mut summary = session.summary.borrow_mut();
                if summary.project_path != project_path || summary.order == index {
                    continue;
                }
                summary.order = index;
            }
            lifecycle.updated.emit(&session.with_activity());
            changed = true;
        }
        changed
    }
    /// The ids of the sessions of `prefix` or of a project under it.
    fn ids_under(&self, prefix: &str) -> Vec<String> {
        let under = |session: &Rc<Session>| {
            let summary = session.summary.borrow();
            let nested = summary.project_path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(path::SEP));
            (summary.project_path == prefix || nested).then(|| summary.id.clone())
        };
        self.0.borrow().values().filter_map(under).collect()
    }
    fn ids(&self) -> Vec<String> {
        self.0.borrow().keys().cloned().collect()
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        let Some(session) = self.find(id) else { return Subscription::new(|| {}) };
        let output = session.output.on(move |data| on_output(data));
        let exit = session.exit.on(move |code| on_exit(*code));
        Subscription::new(move || {
            output.off();
            exit.off();
        })
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        let account = |session: &Rc<Session>| {
            let summary = session.summary.borrow();
            summary.account_id.clone().filter(|account_id| summary.status == SessionStatus::Running && !account_id.is_empty())
        };
        self.0.borrow().values().filter_map(account).collect()
    }
    /// Feed the session's output to its buffer, its tracker and its listeners.
    fn output(&self, session: &Rc<Session>, data: &str, lifecycle: &SessionLifecycle) {
        if !self.is_current(session) {
            return;
        }
        session.buffer.borrow_mut().append(data);
        session.tracker.note_output(data, None);
        session.output.emit(&data.to_owned());
        lifecycle.output.emit(&SessionOutput { id: session.id(), data: data.to_owned() });
    }
}

/// How many times [`ISessionManager::settle_resize`] asks tmux before giving up. Each check runs after the session's next output, so a busy
/// session can't turn the wait into a burst of tmux calls.
const MAX_RESIZE_CHECKS: i64 = 20;

/// A session's next output, its exit or close, or `signal`. Armed when made, so output arriving while the caller awaits something else is not
/// missed. Settling or `cancel` removes the listeners.
struct NextSessionEvent {
    happened: Deferred<()>,
    listeners: [Subscription; 3],
    signal: Option<(AbortSignal, u64)>,
}
impl NextSessionEvent {
    fn new(session: &Session, signal: Option<&AbortSignal>) -> Self {
        let happened = Deferred::new();
        let done = || {
            let happened = happened.clone();
            move || {
                happened.resolve(());
            }
        };
        let (output, exit, closed, aborted) = (done(), done(), done(), done());
        let listeners = [session.output.on(move |_| output()), session.exit.on(move |_| exit()), session.closed.on(move |()| closed())];
        let signal = signal.map(|signal| (signal.clone(), signal.on_abort(move |_| aborted())));
        Self { happened, listeners, signal }
    }
    fn cancel(&self) {
        self.listeners.iter().for_each(Subscription::off);
        if let Some((signal, id)) = &self.signal {
            signal.off(*id);
        }
    }
    async fn wait(self) {
        self.happened.promise().await;
        self.cancel();
    }
}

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
    fn class_name(&self) -> Cow<'static, str> {
        "SessionError".into()
    }
}

/// In an agent's environment: its session.
const SESSION_ID_ENV: &str = "ORQUESTER_SESSION_ID";
/// In an agent's tmux environment: the account it runs under, read back when its record is lost.
const ACCOUNT_ID_ENV: &str = "ORQUESTER_ACCOUNT_ID";

/// `CreateSessionRequest.initialCommand` as keystrokes, or `None` for nothing to type. The command is TYPED into the fresh PTY (newline
/// appended) exactly like a client keystroke: the shell decides what to run with it; the daemon never executes it out-of-band and never quotes
/// or rewrites it. The route bounds/validates the string (length + no control bytes).
fn initial_command_keys(raw: Option<&str>) -> Option<String> {
    let trimmed = json::non_empty(raw.map(str16::trim))?;
    Some(format!("{trimmed}\n"))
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
    /// Reattach to surviving sessions on boot (the local backend only hands the contributor its records back). A
    /// [`SessionsIndexUnreadableError`] when the tab records did not load.
    async fn reattach(&self) -> Result<()>;
    /// Account ids currently in use by a running session or an unclaimed pane (for the idle-account refresher).
    fn live_account_ids(&self) -> IndexSet<String>;
    /// Panes that survived a boot whose index could not be read: alive, in no list. Known once `reattach()` has settled; none on a backend
    /// whose terminals end with it.
    fn unclaimed_panes(&self) -> Vec<String> {
        Vec::new()
    }
    /// The accounts the unclaimed panes run under: every account while one pane's is unknown.
    fn unclaimed_account_ids(&self) -> IndexSet<String> {
        IndexSet::new()
    }
    /// Let go of the accounts of unclaimed panes that have ended.
    async fn release_ended_panes(&self) {}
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
    /// Every managed account, for an unclaimed pane whose own account is unknown.
    pub all_account_ids: Option<Rc<dyn Fn() -> Vec<String>>>,
}

/// Pick the session backend for this host: the tmux-backed manager only when a `tmux` binary is on PATH AND it is >= 3.2, else the direct
/// PTY backend. The version gate matters: the tmux backend needs `new-session -e KEY=VAL` and `window-size latest` (both 3.2+), so on an
/// older tmux every create would fail on the unknown `-e` flag and all terminals would be unusable.
pub fn create_session_manager(registry: Rc<dyn SessionRegistry>, tmux: Rc<dyn SessionTmux>, index_path: &str, options: SessionManagerOptions) -> Rc<dyn ISessionManager> {
    if tmux_available() && tmux_version_ok() {
        console::log("sessions: tmux-backed backend (sessions persist across daemon restarts)");
        return SessionManager::new(registry, tmux, index_path, options);
    }
    console::log(
        "sessions: usable tmux (>= 3.2) not found on PATH — using direct node-pty backend (sessions do NOT survive a daemon restart; install tmux >= 3.2 to enable persistence)",
    );
    LocalSessionManager::new(registry, options, Some(index_path.to_owned()))
}

/// The entry `req` launches, which must be there and enabled.
fn launchable(registry: &dyn SessionRegistry, req: &CreateSessionRequest) -> Result<RegistryEntry> {
    let entry = registry.get(&req.ref_id).filter(|entry| entry.enabled && json::non_empty(entry.resolved_bin.as_deref()).is_some());
    entry.ok_or_else(|| SessionError::new(format!("Registry entry \"{}\" is not available.", req.ref_id)).into())
}

impl SessionManagerOptions {
    /// What the launch's account adds to it. Its `account_id` is the EFFECTIVE account the session runs under (explicit, or the agent's
    /// default), NOT the raw request value: recording this keeps `live_account_ids()` honest, so the idle-account refresher never rotates a
    /// live account's single-use refresh token. An agent whose requested account did not resolve is refused, so it never runs under the
    /// System login unasked.
    async fn extra_env(&self, entry: &RegistryEntry, req: &CreateSessionRequest) -> Result<SessionExtraEnv> {
        let resolved = match &self.resolve_extra_env {
            Some(resolve) => resolve(entry.clone(), SessionExtraEnvContext { account_id: req.account_id.clone() }).await,
            None => Ok(None),
        };
        let extra = match resolved {
            Ok(resolved) => resolved.unwrap_or_default(),
            Err(error) if error.is::<SessionError>() => return Err(error),
            Err(error) => return Err(SessionError::new(error.message()).into()),
        };
        let requested = json::non_empty(req.account_id.as_deref()).filter(|id| entry.kind == RegistryKind::Agent && *id != SYSTEM_ACCOUNT_ID);
        if requested.is_some() && extra.account_id.as_deref() != requested {
            return Err(SessionError::new(format!("That account cannot run \"{}\".", entry.name)).into());
        }
        Ok(extra)
    }
    /// What an agent's launch gets besides: the hook delivery env, and its managed hooks, installed before the process spawns (the agent reads
    /// its config at startup). Installing them is best-effort and never blocks a launch.
    async fn prepare_agent(&self, entry: &RegistryEntry, id: &str, env: &mut Env, extra_env: &Env) {
        if entry.kind != RegistryKind::Agent {
            return;
        }
        env.insert(SESSION_ID_ENV.to_owned(), id.to_owned());
        if let Some(daemon_sock_path) = json::non_empty(self.daemon_sock_path.as_deref()) {
            env.insert("ORQUESTER_DAEMON_SOCK".to_owned(), daemon_sock_path.to_owned());
        }
        if let Some(on_agent_launch) = &self.on_agent_launch {
            let _ = on_agent_launch(entry.clone(), extra_env.clone()).await;
        }
    }
}

/// Where a new session runs and how big it is.
struct Placement {
    cols: i64,
    rows: i64,
    cwd: String,
    project_path: String,
}
impl Placement {
    fn of(req: &CreateSessionRequest) -> Self {
        let cwd = json::non_empty(req.cwd.as_deref()).or(json::non_empty(req.project_path.as_deref()));
        Self {
            cols: req.cols.filter(|cols| *cols > 0).unwrap_or(80),
            rows: req.rows.filter(|rows| *rows > 0).unwrap_or(24),
            cwd: cwd.map_or_else(os::homedir, str::to_owned),
            project_path: req.project_path.clone().unwrap_or_default(),
        }
    }
    fn summary(&self, id: &str, entry: &RegistryEntry, req: &CreateSessionRequest, account_id: Option<String>, order: i64) -> SessionSummary {
        SessionSummary {
            id: id.to_owned(),
            kind: entry.kind,
            ref_id: entry.id.clone(),
            account_id,
            title: json::non_empty(req.title.as_deref()).unwrap_or(&entry.name).to_owned(),
            project_path: self.project_path.clone(),
            cwd: self.cwd.clone(),
            cols: self.cols,
            rows: self.rows,
            status: SessionStatus::Running,
            order,
            created_at: rt::date::now_iso(),
            ..Default::default()
        }
    }
}

fn build_launch_command(entry: &RegistryEntry, tmux: bool, resume_args: Vec<String>) -> LaunchCommand {
    let bin = entry.resolved_bin.clone().unwrap_or_default();
    let mut args = entry.args.clone().unwrap_or_default();

    if entry.kind == RegistryKind::Shell {
        if tmux && !args.iter().any(|arg| arg == "-l" || arg == "--login") {
            args.push("-l".to_owned());
        }
        return LaunchCommand { bin, args };
    }

    // Resume args go LAST, after the entry's own flags: codex resumes through a `resume <id>` subcommand, and a subcommand has to follow the
    // global options.
    args.extend(resume_args);

    let shell = if entry.launch_via_shell == Some(true) { session_command_shell() } else { None };
    let Some(shell) = shell else { return LaunchCommand { bin, args } };
    let command_flag = if path::basename(&shell) == "bash" { "-lc" } else { "-c" };
    let through_shell = [command_flag, "\"$@\"", "orquester-launch", &bin].map(str::to_owned).into_iter().chain(args);
    match session_env_command() {
        Some(env_command) => LaunchCommand { bin: env_command, args: [format!("SHELL={shell}"), shell].into_iter().chain(through_shell).collect() },
        None => LaunchCommand { args: through_shell.collect(), bin: shell },
    }
}

/// CLI args that resume `conversation_id` with this agent; empty when it cannot be (no resume flag, or an id no agent writes).
///
/// Ids come from the agents' own history dirs (uuids, or a filename stem), so anything outside that shape is a client bug or an attack and
/// is dropped rather than launched. An id can never arrive at the agent as a flag, nor walk out of its history dir. A value that is not a
/// string on the wire is absent here.
pub fn resume_launch_args(entry: &RegistryEntry, conversation_id: Option<&str>) -> Vec<String> {
    let id = str16::trim(conversation_id.unwrap_or(""));
    // A `..` segment can never name a real conversation, and an agent that resolves the id inside its own history dir would walk out of it.
    if !rt::re!(r"^[\w.][\w.\-/]*$").test(id) || id.split('/').any(|segment| segment == "..") {
        return vec![];
    }
    resume_args_for(&entry.id, id)
}

fn is_env_name(key: &str) -> bool {
    rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(key)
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
        match &self.dir {
            Some(dir) => fs::rm(dir, RmOptions::RECURSIVE_FORCE).await,
            None => Ok(()),
        }
    }
}

/// Wrap `launch` in a private one-shot script that applies `env` and `unset` and removes itself: addon env may hold launch credentials,
/// which must not show in an argv. With nothing to apply, `launch` as it is.
pub async fn write_addon_env_launch_script(launch: LaunchCommand, env: &Env, unset: &[String]) -> Result<AddonEnvLaunch> {
    let exports: Vec<_> = (env.iter().filter(|(key, value)| is_env_name(key) && !value.contains('\0')))
        .map(|(key, value)| format!("export {key}={}", shell_word(value)))
        .collect();
    let unsets: Vec<_> = unset.iter().filter(|key| is_env_name(key)).map(|key| format!("unset {key}")).collect();
    let LaunchCommand { bin, args } = launch;
    if exports.is_empty() && unsets.is_empty() {
        return Ok(AddonEnvLaunch { bin, args, dir: None });
    }

    let Some(shell) = session_command_shell() else {
        return Err(SessionError::new("No usable shell found to prepare addon launch environment.").into());
    };

    let dir = fs::mkdtemp(&path::join(&[&os::tmpdir(), "orquester-launch-"])).await?;
    let script = path::join(&[&dir, "launch.sh"]);
    let command: Vec<_> = [&bin].into_iter().chain(&args).map(|word| shell_word(word)).collect();
    let head = ["#!/bin/sh", "script_dir=${0%/*}", "rm -f -- \"$0\"", "rmdir \"$script_dir\" 2>/dev/null || true"].map(str::to_owned);
    let lines: Vec<_> = head.into_iter().chain(unsets).chain(exports).chain([format!("exec {}", command.join(" ")), String::new()]).collect();
    if let Err(error) = fs::write_file_with(&script, lines.join("\n"), WriteFileOptions { mode: 0o600, ..Default::default() }).await {
        let _ = fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await;
        return Err(error);
    }
    Ok(AddonEnvLaunch { bin: shell, args: vec![script], dir: Some(dir) })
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
    sessions: Sessions,
    /// What `sessions.json` held that this build cannot read, written back as found.
    index_preserved: RefCell<SessionsIndexPreserved>,
    /// Why `sessions.json` may not be written this run (it could not be read), or `None`.
    index_blocked: Cell<Option<&'static str>>,
    /// Coalesces resize-driven index writes (≤ one per second) so the latest size persists.
    persist_timer: RefCell<Option<Timer>>,
    /// The account of each unclaimed pane that may run under one; `None` while it is unknown.
    unclaimed_accounts: RefCell<IndexMap<String, Option<String>>>,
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
            sessions: Sessions::default(),
            index_preserved: RefCell::default(),
            index_blocked: Cell::new(None),
            persist_timer: RefCell::new(None),
            unclaimed_accounts: RefCell::default(),
        })
    }

    /// The body of [`ISessionManager::create`].
    async fn launch(self: Rc<Self>, req: CreateSessionRequest) -> Result<SessionSummary> {
        let entry = launchable(&*self.registry, &req)?;
        let SessionExtraEnv { env: extra_env, unset, account_id } = self.options.extra_env(&entry, &req).await?;

        let place = Placement::of(&req);
        let id = rt::crypto::random_uuid();
        let order = self.sessions.next_order(&place.project_path);
        let session = self.sessions.add(place.summary(&id, &entry, &req, account_id.clone(), order), None, &self.lifecycle);

        // 1) Spawn the command INSIDE tmux (detached), 2) attach a streaming PTY to it. tmux owns the process group, so a daemon restart leaves
        // it running. The pane inherits the tmux server's global environment plus the session's `-e` vars, and its PATH from the new-session
        // client. Registry env is non-secret and can use tmux -e; addon env may contain launch credentials, so it is injected through a private
        // one-shot wrapper script instead of argv-visible -e.
        let mut env: Env = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")].map(|(key, value)| (key.to_owned(), value.to_owned())).into();
        env.extend(entry.env.clone().unwrap_or_default());

        // The plugins' NODE_OPTIONS preload, appended after the launcher env is applied, as on the direct backend: to nothing when the launcher
        // unsets NODE_OPTIONS, else to the addon wrapper's value when it sets one, else the entry's `-e` one, else the server's global one. The
        // result goes where it takes effect last: the wrapper (its unset/export run after `-e`) when the launcher touches NODE_OPTIONS, else
        // this session's own `-e`; never the global env, which every session on the server shares.
        const NODE_OPTIONS: &str = "NODE_OPTIONS";
        let mut addon_env = extra_env.clone();
        if session_node_preload().is_some() {
            let unsets = unset.iter().any(|key| key == NODE_OPTIONS);
            let from_wrapper = unsets || extra_env.contains_key(NODE_OPTIONS);
            let existing = if unsets {
                None
            } else if from_wrapper {
                extra_env.get(NODE_OPTIONS).cloned()
            } else if let Some(own) = env.get(NODE_OPTIONS) {
                Some(own.clone())
            } else {
                self.tmux.inherited_env_value(NODE_OPTIONS).await
            };
            if let Some(node_options) = session_node_options(existing.as_deref()) {
                let target = if from_wrapper { &mut addon_env } else { &mut env };
                target.insert(NODE_OPTIONS.to_owned(), node_options);
            }
        }

        if entry.kind == RegistryKind::Agent {
            env.insert(ACCOUNT_ID_ENV.to_owned(), account_id.unwrap_or_else(|| SYSTEM_ACCOUNT_ID.to_owned()));
        }
        self.options.prepare_agent(&entry, &id, &mut env, &extra_env).await;

        // A bare shell launched via `tmux new-session -- bash` runs non-interactively and exits immediately, so shell-kind entries launch as LOGIN
        // shells (`-l`, what a terminal emulator does). Some agents (OpenCode on locked service users) also need to be spawned as a child of a
        // real shell.
        let base_launch = build_launch_command(&entry, true, resume_launch_args(&entry, req.resume_conversation_id.as_deref()));
        let wrapped = match write_addon_env_launch_script(base_launch, &addon_env, &unset).await {
            Ok(wrapped) => wrapped,
            Err(error) => {
                self.sessions.remove(&id);
                return Err(SessionError::new(error.message()).into());
            }
        };
        let Placement { cols, rows, cwd, .. } = place;
        let command = NewSessionOptions { id: id.clone(), cols, rows, cwd, env, bin: wrapped.bin.clone(), args: wrapped.args.clone() };
        if let Err(error) = self.tmux.new_session(command).await {
            self.sessions.remove(&id);
            wrapped.cleanup().await?;
            return Err(SessionError::new(error.message()).into());
        }
        set_timeout(30_000, move || {
            rt::spawn(async move { wrapped.cleanup().await }).detach();
        })
        .unref();

        if !self.sessions.is_current(&session) {
            self.kill_tmux_session(&id);
            return Err(SessionError::new("Session was closed before launch completed.").into());
        }
        if let Err(error) = self.attach(&session) {
            self.sessions.remove(&id);
            self.kill_tmux_session(&id);
            return Err(SessionError::new(error.message()).into());
        }

        // Type the launch command as soon as the attach PTY exists. Ordering is safe without any delay: the bytes queue in the attach client's
        // stdin (and then in the pane's tty) until the shell's first read.
        if let Some(keys) = initial_command_keys(req.initial_command.as_deref()) {
            self.input(&id, &keys);
        }

        self.lifecycle.created.emit(&session.with_activity());
        self.persist_index_now();
        Ok(session.with_activity())
    }
    /// Open (or re-open, after restart) the streaming `tmux attach` PTY for a session and wire its data/exit into the session's emitters and
    /// the lifecycle.
    fn attach(&self, session: &Rc<Session>) -> Result<()> {
        let id = session.id();
        // The multiplexer vars must not reach the client: when the daemon itself runs inside a tmux pane, tmux applies its nesting guard to
        // `attach` REGARDLESS of the `-S` socket and refuses, so the tab would stay silently blank.
        let mut env = session_env_base();
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
        let options = {
            let summary = session.summary.borrow();
            IPtyForkOptions {
                name: Some("xterm-256color".to_owned()),
                cwd: Some(summary.cwd.clone()),
                cols: Some(summary.cols),
                rows: Some(summary.rows),
                env: Some(env),
                ..Default::default()
            }
        };
        let pty = self.tmux.spawn_attach(&id, options)?;
        *session.pty.borrow_mut() = Some(pty.clone());
        session.attach_pending.set(false);

        let (me, weak) = (self.me.clone(), Rc::downgrade(session));
        pty.on_data(move |data| {
            if let (Some(me), Some(session)) = (me.upgrade(), weak.upgrade()) {
                me.sessions.output(&session, data, &me.lifecycle);
            }
        });
        let (me, weak) = (self.me.clone(), Rc::downgrade(session));
        pty.on_exit(move |event| {
            let (Some(me), Some(session)) = (me.upgrade(), weak.upgrade()) else { return };
            // If `close()`/`close_all()` already removed (or replaced) this session, the PTY death is the side effect of our own kill, not a real
            // command exit: no trailing "exited" AFTER "closed" (it would resurrect a ghost tab in the UI).
            if !me.sessions.is_current(&session) {
                session.pty.take();
                return;
            }
            let exit_code = event.exit_code;
            // The attach PTY exits when the tmux SESSION ends (command exited, default remain-on-exit off), when the daemon shuts down, OR when
            // only the client ended (detached with prefix-d, killed). tmux tells: while the session is alive, or tmux cannot tell, the status
            // stays running, and the next resize or input attaches again, or the next boot when this one is shutting down.
            rt::spawn(async move {
                // Closed while tmux was asked: "closed" is out already, as above.
                if me.tmux.has_session(&session.id()).await.unwrap_or(true) || !me.sessions.is_current(&session) {
                    // `shutdown()` has taken the PTY already.
                    session.attach_pending.set(session.pty.take().is_some());
                    return;
                }
                session.exited(exit_code, &me.lifecycle);
                me.persist_index_now();
            })
            .detach();
        });
        Ok(())
    }
    /// Attach a session that runs on without an attach PTY.
    fn retry_attach(&self, id: &str) {
        if let Some(session) = self.sessions.find(id).filter(|session| session.attach_pending.get()) {
            // Still no PTY to be had: the next resize or input tries again.
            let _ = self.attach(&session);
        }
    }
    /// Learn from the panes' own tmux environments which accounts the unclaimed ones run under.
    async fn hold_unclaimed_accounts(&self, panes: &[String]) {
        for id in panes {
            let env = self.tmux.session_env(id).await;
            // Only an agent has the session id, and only an agent runs under an account.
            if env.as_ref().is_some_and(|env| !env.contains_key(SESSION_ID_ENV)) {
                continue;
            }
            let account_id = env.and_then(|env| env.get(ACCOUNT_ID_ENV).cloned());
            if account_id.as_deref() != Some(SYSTEM_ACCOUNT_ID) {
                self.unclaimed_accounts.borrow_mut().insert(id.clone(), account_id);
            }
        }
    }
    /// `void tmux.killSession(id)`.
    fn kill_tmux_session(&self, id: &str) {
        let (tmux, id) = (self.tmux.clone(), id.to_owned());
        rt::spawn(async move { tmux.kill_session(&id).await }).detach();
    }
    /// Persist the index ≤ once/second; coalesces a burst of resizes into one write.
    fn schedule_persist(&self) {
        if self.persist_timer.borrow().is_some() {
            return;
        }
        let me = self.me.clone();
        let timer = set_timeout(1000, move || {
            if let Some(me) = me.upgrade() {
                me.persist_timer.take();
                me.persist_index_now();
            }
        });
        *self.persist_timer.borrow_mut() = Some(timer);
    }
    /// Best-effort persist of running sessions; never fails (logs and moves on). Atomic: an interrupted or concurrent write can never leave a
    /// half-written sessions.json, which `reattach` would take for a corrupt one and then refuse to reap orphans.
    async fn persist_index(&self) {
        if let Some(reason) = self.index_blocked.get() {
            warn_blocked_index_once(&self.index_path, reason);
            return;
        }
        let mut sessions: Vec<_> = self.sessions.all().iter().filter(|session| session.is_running()).map(|session| session.record()).collect();
        // Agent-chat tabs live in the same file but are owned by the chat manager; this stays their only writer.
        let contributor = self.options.index_contributor.as_ref();
        match contributor.map_or(Ok(vec![]), |contributor| contributor.records()) {
            Ok(records) => sessions.extend(records.iter().map(json::to_value)),
            Err(error) => console::error(&format!("Failed to collect agent-chat session records {error:?}")),
        }
        let pending = contributor.map(|contributor| contributor.pending_thread_deletes()).unwrap_or_default();
        let content = index_content(sessions, pending, &self.index_preserved.borrow());
        write_sessions_index(self.index_path.clone(), content).await;
    }
    /// Kill everything (tmux sessions included). Test/teardown helper.
    pub fn close_all(&self) {
        for id in self.sessions.ids() {
            self.close(&id);
        }
    }
}
#[async_trait(?Send)]
impl ISessionManager for SessionManager {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        // A dropped request must not leave a half-launched session behind.
        let Some(me) = self.me.upgrade() else { return Err(SessionError::new("The session manager is gone.").into()) };
        rt::spawn(async move { me.launch(req).await }).await
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        self.sessions.list(project_path)
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.find(id).map(|session| session.with_activity())
    }
    async fn scrollback(&self, id: &str) -> String {
        let Some(session) = self.sessions.find(id) else { return String::new() };
        if session.is_running() {
            let captured = self.tmux.capture_pane(id).await;
            if !captured.is_empty() {
                return captured;
            }
        }
        session.buffer.borrow_mut().value()
    }
    fn activity(&self, id: &str) -> Option<SessionActivity> {
        self.sessions.find(id).map(|session| session.tracker.snapshot())
    }
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        self.sessions.agent_event(id, req)
    }
    fn input(&self, id: &str, data: &str) {
        self.retry_attach(id);
        self.sessions.input(id, data);
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        self.retry_attach(id);
        // Resizing the attach PTY drives tmux (window-size latest); tmux then resizes the pane the command sees.
        let Some(session) = self.sessions.resize_pty(id, cols, rows) else { return };
        {
            let mut summary = session.summary.borrow_mut();
            if summary.cols == cols && summary.rows == rows {
                return;
            }
            summary.cols = cols;
            summary.rows = rows;
        }
        // tmux applies it once its client has handled the SIGWINCH (`settle_resize`).
        *session.pending_size.borrow_mut() = Some(Rc::new(TerminalSize { cols, rows }));
        // Persist the new size (coalesced) so a daemon restart reattaches at it rather than the 80×24 default.
        self.schedule_persist();
    }
    /// The attach PTY's ioctl only signals the tmux client, which tells the server, which resizes the pane and redraws the client. So check
    /// the client's size in tmux now and again after each output chunk (that redraw is output), never on a timer.
    async fn settle_resize(&self, id: &str, signal: Option<AbortSignal>) {
        let Some(session) = self.sessions.find(id) else { return };
        for _ in 0..MAX_RESIZE_CHECKS {
            let target = session.pending_size.borrow().clone();
            let Some(target) = target else { return };
            let aborted = signal.as_ref().is_some_and(AbortSignal::aborted);
            if session.pty().is_none() || aborted || !self.sessions.is_current(&session) {
                return;
            }
            let next = NextSessionEvent::new(&session, signal.as_ref());
            let sizes = self.tmux.client_sizes(id).await;
            if sizes.contains(&target) {
                next.cancel();
                let mut pending = session.pending_size.borrow_mut();
                if pending.as_ref().is_some_and(|pending| Rc::ptr_eq(pending, &target)) {
                    *pending = None;
                }
                return;
            }
            next.wait().await;
        }
    }
    fn rename(&self, id: &str, title: &str, _opts: RenameSessionOptions) -> Option<SessionSummary> {
        let session = self.sessions.rename(id, title, &*self.registry, &self.lifecycle)?;
        self.persist_index_now();
        Some(session.with_activity())
    }
    fn reorder(&self, project_path: &str, ids: &[String]) {
        if self.sessions.reorder(project_path, ids, &self.lifecycle) {
            self.persist_index_now();
        }
    }
    fn close(&self, id: &str) -> bool {
        let Some(session) = self.sessions.find(id) else { return false };
        session.kill_pty();
        // Kill the tmux session too: otherwise the command keeps running headless and would be re-adopted on the next boot.
        self.kill_tmux_session(id);
        session.tracker.dispose();
        self.sessions.remove(id);
        session.closed.emit(&());
        self.lifecycle.closed.emit(&SessionClosed { id: id.to_owned(), rolled_back: None });
        self.persist_index_now();
        true
    }
    fn close_by_project_prefix(&self, prefix: &str) {
        for id in self.sessions.ids_under(prefix) {
            self.close(&id);
        }
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        self.sessions.subscribe(id, on_output, on_exit)
    }
    fn shutdown(&self) {
        for session in self.sessions.all() {
            session.kill_pty();
            session.pty.take();
            session.attach_pending.set(false);
        }
    }
    /// Reconciles live `orq-*` sessions against the on-disk index:
    /// - in index AND alive: re-create the attach PTY (resume the tab)
    /// - in index NOT alive: drop (its command exited while we were down)
    /// - alive NOT in index: reap the orphan (default cleanup policy)
    ///
    /// When tmux cannot list its sessions, every indexed tab is kept and nothing is reaped.
    ///
    /// If the index could not be read (corrupt/unreadable, not merely absent on a first run) we have no trustworthy "known" set, so the orphan-reap pass is
    /// SKIPPED entirely: a single bad sessions.json must never destroy every persisted session.
    async fn reattach(&self) -> Result<()> {
        // `None` when tmux cannot tell: every record then counts as alive, and its attach finds out.
        let live: Option<IndexSet<String>> = match self.tmux.list_sessions().await {
            Ok(ids) => Some(ids.into_iter().collect()),
            Err(error) => {
                console::error(&format!("Could not list the tmux sessions; every tab is kept {error:?}"));
                None
            }
        };
        let may_live = |id: &str| live.as_ref().is_none_or(|live| live.contains(id));
        let SessionsIndexRead { loaded, writable, config: index, preserved } = read_sessions_index(&self.index_path).await;
        // What this build cannot read is written back as found; an index it could not read at all is never written over this run
        // (non-destructive, like the other tolerant stores).
        *self.index_preserved.borrow_mut() = preserved;
        self.index_blocked.set((!writable).then_some(INDEX_UNREADABLE));
        // Fallback sizes for records that predate persisted cols/rows (read before we attach any client, so the windows still hold their
        // pre-restart size).
        let live_sizes = self.tmux.window_sizes().await;
        self.tmux.set_window_size_latest().await;
        // The server's global env is captured from whoever first started it; an older daemon seeded it with ORQUESTER_* secrets, and a new
        // session copies the global env, so scrub it when reattaching to a surviving server.
        self.tmux.scrub_global_secrets().await;

        let mut known: IndexSet<String> = index.sessions.iter().map(|record| record.id.clone()).collect();
        // Agent-chat tabs are host-owned, not tmux-owned: hand them to their contributor and keep their ids in `known` so the orphan reap below
        // never mistakes one for an unclaimed pane.
        let contributor = self.options.index_contributor.as_ref();
        let owned = |record: &SessionRecord| contributor.is_some_and(|contributor| contributor.owns(record));
        if let Some(contributor) = contributor {
            let contributed: Vec<_> = index.sessions.iter().filter(|record| contributor.owns(record)).cloned().collect();
            contributor.adopt_pending_thread_deletes(&index.pending_thread_deletes);
            if !contributed.is_empty() {
                contributor.adopt(&contributed);
            }
        }
        for record in &index.sessions {
            // Not a PTY session (the contributor holds it), or its command exited while the daemon was down: forget it.
            if owned(record) || !may_live(&record.id) {
                continue;
            }
            let live_size = live_sizes.get(&record.id);
            let kind = RegistryKind::from_name(record.kind.as_str()).unwrap_or_default();
            let summary = SessionSummary {
                id: record.id.clone(),
                kind,
                ref_id: record.ref_id.clone(),
                // Restore the account pin so `live_account_ids()` still sees a reattached account-pinned session (the refresher's
                // zero-live-session gate depends on it) and the client keeps the tab's account badge.
                account_id: record.account_id.clone(),
                title: record.title.clone(),
                project_path: record.project_path.clone(),
                cwd: record.cwd.clone(),
                // Restore the persisted size so the reattached PTY (and tmux window via window-size latest) match what the agent last drew at.
                // Older records fall back to the live tmux window size, and only to 80×24 if even that is gone. Any imprecision self-heals the
                // first time the tab is viewed (the client re-sends a resize).
                cols: record.cols.or(live_size.map(|size| size.cols)).unwrap_or(80),
                rows: record.rows.or(live_size.map(|size| size.rows)).unwrap_or(24),
                status: SessionStatus::Running,
                order: record.order,
                created_at: record.created_at.clone(),
                // A `kind: "agent"` record with a LIVE tmux pane is a legacy agent-in-terminal tab. It keeps working as a terminal until the
                // user closes it, and the flag is what lets the UI tag it.
                legacy_agent_terminal: (kind == RegistryKind::Agent).then_some(true),
                ..Default::default()
            };
            let session = self.sessions.add(summary, None, &self.lifecycle);
            if let Err(error) = self.attach(&session) {
                // Its command runs on: the tab and its record stay, and the other tabs are still attached.
                session.attach_pending.set(true);
                console::error(&format!("Could not attach to session {}; its tab is attached when it is next used {error:?}", record.id));
            }
        }

        // Panes an earlier index that could not be read left unclaimed (below): still known while they live, so a later boot never reaps them
        // as orphans.
        let mut carried = unclaimed_panes_of(&self.index_preserved.borrow());
        carried.retain(|id| may_live(id));
        known.extend(carried.iter().cloned());

        let unknown = live.iter().flatten().filter(|id| !known.contains(*id)).cloned();
        // With a corrupt index moved aside, the fresh index this run writes would not know the panes that survived the restart, and the NEXT
        // boot would reap them as orphans: they are written as `unclaimedPanes` instead (their records are in the moved-aside file), kept (never
        // attached, never reaped) for as long as they live. While tmux cannot list them, the index says so, and the next boot that can does this.
        let trusted = loaded && !panes_unlisted(&self.index_preserved.borrow());
        let unclaimed = if trusted {
            // Reap orphan tmux sessions (alive but unknown to the index), but only when the index was read successfully, and holds the panes an
            // earlier unreadable one left: otherwise every live session looks "unknown", so reaping would wipe them all.
            unknown.for_each(|id| self.kill_tmux_session(&id));
            carried
        } else {
            carried.iter().cloned().chain(unknown).collect()
        };
        with_unclaimed_panes(&mut self.index_preserved.borrow_mut(), &unclaimed, !trusted && live.is_none());
        self.hold_unclaimed_accounts(&unclaimed).await;

        self.persist_index().await;
        // What was reattachable is reattached; the caller still learns that tab records are missing, so nothing takes a missing tab for a deleted
        // thread, nor an unlisted pane's account home or uploads for orphans, this run.
        let missing = !loaded || panes_unlisted(&self.index_preserved.borrow());
        if missing { Err(SessionsIndexUnreadableError.into()) } else { Ok(()) }
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        let mut ids = self.sessions.live_account_ids();
        ids.extend(self.unclaimed_account_ids());
        ids
    }
    fn unclaimed_panes(&self) -> Vec<String> {
        unclaimed_panes_of(&self.index_preserved.borrow())
    }
    fn unclaimed_account_ids(&self) -> IndexSet<String> {
        let held: Vec<_> = self.unclaimed_accounts.borrow().values().cloned().collect();
        let every = || self.options.all_account_ids.as_ref().map(|all| all()).unwrap_or_default();
        held.into_iter().flat_map(|account_id| account_id.map_or_else(every, |id| vec![id])).collect()
    }
    async fn release_ended_panes(&self) {
        let panes: Vec<_> = self.unclaimed_accounts.borrow().keys().cloned().collect();
        for id in panes {
            // Held on while tmux cannot tell.
            if !self.tmux.has_session(&id).await.unwrap_or(true) {
                self.unclaimed_accounts.borrow_mut().shift_remove(&id);
            }
        }
    }
    fn persist_index_now(&self) {
        if let Some(me) = self.me.upgrade() {
            rt::spawn(async move { me.persist_index().await }).detach();
        }
    }
}

/// Await every in-flight index write (optionally for one path). The drain seam tests wait on instead of sleeping: `persist_index_now()` is
/// fire-and-forget, so without it a teardown can race a temp file into existence.
pub async fn drain_session_index_writes(index_path: Option<&str>) {
    let pending: Vec<_> = SESSION_INDEX_WRITES.with_borrow(|writes| match index_path {
        None => writes.values().cloned().collect(),
        Some(index_path) => writes.get(index_path).cloned().into_iter().collect(),
    });
    for write in pending {
        write.await;
    }
}

thread_local! {
    /// The last write asked for of each path.
    static SESSION_INDEX_WRITES: RefCell<IndexMap<String, Promise<()>>> = RefCell::default();
    /// The paths [`warn_blocked_index_once`] has warned of.
    static WARNED_BLOCKED_INDEXES: RefCell<IndexSet<String>> = RefCell::default();
}

/// Why an index that could not be read is not written.
const INDEX_UNREADABLE: &str = "the sessions index could not be read";

fn warn_blocked_index_once(index_path: &str, reason: &str) {
    if WARNED_BLOCKED_INDEXES.with_borrow_mut(|warned| warned.insert(index_path.to_owned())) {
        console::error(&format!("sessions.json is not written this run: {reason} ({index_path})"));
    }
}

/// The text of `sessions.json`.
fn index_content(mut sessions: Vec<Value>, pending_thread_deletes: Vec<String>, preserved: &SessionsIndexPreserved) -> String {
    sessions.extend(preserved.rejected.iter().cloned());
    let mut index = preserved.extra.clone();
    index.insert("version".to_owned(), json!(1));
    index.insert("sessions".to_owned(), sessions.into());
    index.insert("pendingThreadDeletes".to_owned(), pending_thread_deletes.into());
    format!("{}\n", json::stringify_pretty(&index, 2))
}

/// Atomic write of `sessions.json`: a UNIQUE temp file, then a rename. Unique per write, not a fixed `<path>.tmp`: two writes in flight at once
/// (a resize coalesce landing beside an agent-chat tab's `persist_index_now`) would otherwise interleave in the same temp file and the rename
/// publish the mixture. Writes are additionally serialised per path, so a slower older payload can never win the rename race against a newer one.
async fn write_sessions_index(index_path: String, content: String) {
    let previous = SESSION_INDEX_WRITES.with_borrow(|writes| writes.get(&index_path).cloned());
    let run = {
        let index_path = index_path.clone();
        rt::spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let tmp_path = format!("{index_path}.{}.{}.tmp", rt::process::pid(), rt::crypto::random_uuid());
            let written: Result<()> = async {
                fs::mkdir(&path::dirname(&index_path), MkdirOptions::RECURSIVE).await?;
                fs::write_file(&tmp_path, &content).await?;
                fs::rename(&tmp_path, &index_path).await
            }
            .await;
            if let Err(error) = written {
                console::error(&format!("Failed to persist sessions index {error:?}"));
                let _ = fs::rm(&tmp_path, RmOptions::FORCE).await;
            }
        })
    };
    SESSION_INDEX_WRITES.with_borrow_mut(|writes| writes.insert(index_path.clone(), run.clone()));
    run.clone().await;
    SESSION_INDEX_WRITES.with_borrow_mut(|writes| {
        if writes.get(&index_path).is_some_and(|last| last.ptr_eq(&run)) {
            writes.shift_remove(&index_path);
        }
    });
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
    sessions: Sessions,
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
            sessions: Sessions::default(),
            index_preserved: RefCell::default(),
            index_blocked: Cell::new(None),
        })
    }

    /// The body of [`ISessionManager::create`].
    async fn launch(self: Rc<Self>, req: CreateSessionRequest) -> Result<SessionSummary> {
        let entry = launchable(&*self.registry, &req)?;
        let SessionExtraEnv { env: extra_env, unset, account_id } = self.options.extra_env(&entry, &req).await?;

        let place = Placement::of(&req);
        let id = rt::crypto::random_uuid();
        let order = self.sessions.next_order(&place.project_path);

        let launch = build_launch_command(&entry, false, resume_launch_args(&entry, req.resume_conversation_id.as_deref()));
        let mut env = session_env_base();
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
        env.insert("PATH".to_owned(), session_path());
        env.extend(entry.env.clone().unwrap_or_default());
        env.extend(extra_env.clone());
        // The direct backend has no launch wrapper, so honor `unset` by removing those keys from the child's environment before spawning.
        for key in &unset {
            env.shift_remove(key);
        }
        // The plugins' NODE_OPTIONS preload, appended to whatever NODE_OPTIONS the child would otherwise get.
        if let Some(node_options) = session_node_options(env.get("NODE_OPTIONS").map(String::as_str)) {
            env.insert("NODE_OPTIONS".to_owned(), node_options);
        }

        self.options.prepare_agent(&entry, &id, &mut env, &extra_env).await;

        let options = IPtyForkOptions {
            name: Some("xterm-256color".to_owned()),
            cwd: Some(place.cwd.clone()),
            cols: Some(place.cols),
            rows: Some(place.rows),
            env: Some(env),
            ..Default::default()
        };
        let pty = pty::spawn(&launch.bin, &launch.args, options)?;

        let session = self.sessions.add(place.summary(&id, &entry, &req, account_id, order), Some(pty.clone()), &self.lifecycle);

        let (me, weak) = (self.me.clone(), Rc::downgrade(&session));
        pty.on_data(move |data| {
            if let (Some(me), Some(session)) = (me.upgrade(), weak.upgrade()) {
                me.sessions.output(&session, data, &me.lifecycle);
            }
        });
        let (me, weak) = (self.me.clone(), Rc::downgrade(&session));
        pty.on_exit(move |event| {
            let (Some(me), Some(session)) = (me.upgrade(), weak.upgrade()) else { return };
            // Closed already: see the tmux backend.
            if me.sessions.is_current(&session) {
                session.exited(event.exit_code, &me.lifecycle);
            } else {
                session.pty.take();
            }
        });

        // Typed, not executed, and queued in the child's tty until it reads: no delay needed.
        if let Some(keys) = initial_command_keys(req.initial_command.as_deref()) {
            self.input(&id, &keys);
        }

        self.lifecycle.created.emit(&session.with_activity());
        Ok(session.with_activity())
    }
    /// Synchronous hot-ring snapshot.
    pub fn buffer(&self, id: &str) -> String {
        self.sessions.find(id).map(|session| session.buffer.borrow_mut().value()).unwrap_or_default()
    }
    /// Kill everything (daemon shutdown / teardown).
    pub fn close_all(&self) {
        for id in self.sessions.ids() {
            self.close(&id);
        }
    }
}
#[async_trait(?Send)]
impl ISessionManager for LocalSessionManager {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        // A dropped request must not leave a half-launched session behind.
        let Some(me) = self.me.upgrade() else { return Err(SessionError::new("The session manager is gone.").into()) };
        rt::spawn(async move { me.launch(req).await }).await
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        self.sessions.list(project_path)
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.find(id).map(|session| session.with_activity())
    }
    /// No durable store here; the hot in-memory ring is the only scrollback.
    async fn scrollback(&self, id: &str) -> String {
        self.buffer(id)
    }
    fn activity(&self, id: &str) -> Option<SessionActivity> {
        self.sessions.find(id).map(|session| session.tracker.snapshot())
    }
    fn agent_event(&self, id: &str, req: &AgentEventRequest) -> bool {
        self.sessions.agent_event(id, req)
    }
    fn input(&self, id: &str, data: &str) {
        self.sessions.input(id, data);
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        if let Some(session) = self.sessions.resize_pty(id, cols, rows) {
            let mut summary = session.summary.borrow_mut();
            summary.cols = cols;
            summary.rows = rows;
        }
    }
    fn rename(&self, id: &str, title: &str, _opts: RenameSessionOptions) -> Option<SessionSummary> {
        let session = self.sessions.rename(id, title, &*self.registry, &self.lifecycle)?;
        Some(session.with_activity())
    }
    fn reorder(&self, project_path: &str, ids: &[String]) {
        self.sessions.reorder(project_path, ids, &self.lifecycle);
    }
    fn close(&self, id: &str) -> bool {
        let Some(session) = self.sessions.find(id) else { return false };
        session.kill_pty();
        session.tracker.dispose();
        self.sessions.remove(id);
        self.lifecycle.closed.emit(&SessionClosed { id: id.to_owned(), rolled_back: None });
        true
    }
    fn close_by_project_prefix(&self, prefix: &str) {
        for id in self.sessions.ids_under(prefix) {
            self.close(&id);
        }
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        self.sessions.subscribe(id, on_output, on_exit)
    }
    /// These PTYs are children of the daemon, so they die with it regardless; kill them explicitly and forget so nothing is left headless.
    fn shutdown(&self) {
        self.close_all();
    }
    /// Nothing of this backend's to reattach, but the agent-chat tabs in the same index are handed back to their contributor.
    async fn reattach(&self) -> Result<()> {
        let (Some(contributor), Some(index_path)) = (&self.options.index_contributor, json::non_empty(self.index_path.as_deref())) else {
            return Ok(());
        };
        let SessionsIndexRead { loaded, writable, config, preserved } = read_sessions_index(index_path).await;
        *self.index_preserved.borrow_mut() = preserved;
        self.index_blocked.set((!writable).then_some(INDEX_UNREADABLE));
        if !loaded {
            // The tab records did not load: nothing may take a missing tab for a deleted thread.
            return Err(SessionsIndexUnreadableError.into());
        }
        let contributed: Vec<_> = config.sessions.iter().filter(|record| contributor.owns(record)).cloned().collect();
        contributor.adopt(&contributed);
        contributor.adopt_pending_thread_deletes(&config.pending_thread_deletes);
        Ok(())
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        self.sessions.live_account_ids()
    }
    /// Persist ONLY the contributor's records: writing a direct PTY would make `reattach` resurrect a dead tab.
    fn persist_index_now(&self) {
        let (Some(contributor), Some(index_path)) = (&self.options.index_contributor, json::non_empty(self.index_path.as_deref())) else {
            return;
        };
        if let Some(reason) = self.index_blocked.get() {
            warn_blocked_index_once(index_path, reason);
            return;
        }
        let records = match contributor.records() {
            Ok(records) => records.iter().map(json::to_value).collect(),
            Err(error) => {
                console::error(&format!("Failed to collect agent-chat session records {error:?}"));
                return;
            }
        };
        // Same atomic, uniquely-named, serialised write as the tmux backend.
        let content = index_content(records, contributor.pending_thread_deletes(), &self.index_preserved.borrow());
        rt::spawn(write_sessions_index(index_path.to_owned(), content)).detach();
    }
}

/// `reattach()` could not read the sessions index (unreadable or corrupt), or tmux has not listed the panes an earlier unreadable one lost: a
/// tab missing from the list may still exist. Callers must not treat a missing tab as a deleted thread this run (queued merges).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionsIndexUnreadableError;
impl ErrorClass for SessionsIndexUnreadableError {
    fn name(&self) -> Cow<'static, str> {
        "SessionsIndexUnreadableError".into()
    }
    fn message(&self) -> String {
        "The sessions index could not be read, at this start or an earlier one; tab records are missing.".into()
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
/// - missing: loaded, empty, writable; but with a corrupt one moved aside next to it, the daemon ended before it wrote the new index: NOT
///   loaded, as below;
/// - unreadable (permissions, I/O): NOT loaded and NOT writable for this run: the file may hold good records (the agent-chat tabs among
///   them), so nothing is written over it;
/// - corrupt (bad JSON, another version): moved aside to `sessions.json.corrupt-<stamp>` (kept to look at, never overwritten), NOT loaded,
///   writable from an empty index; if it cannot be moved, not writable;
/// - read: loaded, with the records this build refuses and unknown top-level keys preserved for every rewrite.
pub async fn read_sessions_index(index_path: &str) -> SessionsIndexRead {
    let empty = |loaded, writable| SessionsIndexRead {
        loaded,
        writable,
        config: create_default_sessions_config(),
        preserved: SessionsIndexPreserved::default(),
    };
    let raw = match fs::read_file_to_string(index_path).await {
        Ok(raw) => raw,
        Err(error) if error.code() == Some("ENOENT") => {
            let loaded = !corrupt_index_beside(index_path).await;
            if !loaded {
                console::error("There is no sessions index, only a corrupt one that was moved aside; tab records are missing");
            }
            return empty(loaded, true);
        }
        Err(error) => {
            // Exists but unreadable: do NOT assume empty, and never write over it.
            console::error(&format!("Failed to read sessions index; it is left as it is and not written this run {error:?}"));
            return empty(false, false);
        }
    };
    match parse_index(&raw) {
        Ok((config, preserved)) => {
            if !preserved.rejected.is_empty() {
                console::warn(&format!("sessions.json: {} record(s) this build cannot read are kept in the file untouched", preserved.rejected.len()));
            }
            SessionsIndexRead { loaded: true, writable: true, config, preserved }
        }
        Err(error) => {
            // Corrupt/partial JSON (an interrupted write) or another version: kept aside, never overwritten.
            let aside = format!("{index_path}{CORRUPT_INDEX_SUFFIX}{}", rt::date::now_iso().replace([':', '.'], "-"));
            if fs::rename(index_path, &aside).await.is_ok() {
                console::error(&format!("Failed to parse sessions index; moved it to {aside} {error:?}"));
                return empty(false, true);
            }
            console::error(&format!("Failed to parse sessions index, and could not move it aside; it is not written this run {error:?}"));
            empty(false, false)
        }
    }
}

const CORRUPT_INDEX_SUFFIX: &str = ".corrupt-";

/// Whether an earlier boot moved a corrupt `sessions.json` aside. Also true when the directory cannot tell.
async fn corrupt_index_beside(index_path: &str) -> bool {
    let prefix = format!("{}{CORRUPT_INDEX_SUFFIX}", path::basename(index_path));
    match fs::readdir(&path::dirname(index_path)).await {
        Ok(names) => names.iter().any(|name| name.starts_with(&prefix)),
        Err(error) => error.code() != Some("ENOENT"),
    }
}

fn parse_index(raw: &str) -> Result<(SessionsConfig, SessionsIndexPreserved)> {
    let value = json::parse(raw)?;
    let config = parse_sessions_config(&value)?;
    let mut preserved = SessionsIndexPreserved::default();
    for (key, value) in value.as_object().into_iter().flatten() {
        match key.as_str() {
            "version" | "pendingThreadDeletes" => {}
            "sessions" => {
                let entries = value.as_array().into_iter().flatten();
                preserved.rejected = entries.filter(|entry| SESSION_RECORD_SCHEMA.safe_parse(*entry).is_err()).cloned().collect();
            }
            _ => {
                preserved.extra.insert(key.clone(), value.clone());
            }
        }
    }
    Ok((config, preserved))
}

/// The `sessions.json` key that keeps panes an unreadable index left without a record (see [`SessionManager`]'s reattach).
const UNCLAIMED_PANES_KEY: &str = "unclaimedPanes";

fn unclaimed_panes_of(preserved: &SessionsIndexPreserved) -> Vec<String> {
    let panes = preserved.extra.get(UNCLAIMED_PANES_KEY).and_then(Value::as_array);
    panes.into_iter().flatten().filter_map(|id| json::non_empty(id.as_str())).map(str::to_owned).collect()
}

/// The `sessions.json` key that says panes may live which no index holds: tmux could not list them when the index was unreadable.
const PANES_UNLISTED_KEY: &str = "panesUnlisted";

fn panes_unlisted(preserved: &SessionsIndexPreserved) -> bool {
    preserved.extra.get(PANES_UNLISTED_KEY) == Some(&Value::Bool(true))
}

fn with_unclaimed_panes(preserved: &mut SessionsIndexPreserved, panes: &[String], unlisted: bool) {
    json::delete(&mut preserved.extra, UNCLAIMED_PANES_KEY);
    json::delete(&mut preserved.extra, PANES_UNLISTED_KEY);
    if !panes.is_empty() {
        preserved.extra.insert(UNCLAIMED_PANES_KEY.to_owned(), json!(panes));
    }
    if unlisted {
        preserved.extra.insert(PANES_UNLISTED_KEY.to_owned(), true.into());
    }
}

#[cfg(test)]
#[path = "session_initial_command_test.rs"]
mod session_initial_command_test;
#[cfg(test)]
#[path = "session_launch_env_test.rs"]
mod session_launch_env_test;
#[cfg(test)]
#[path = "session_node_options_test.rs"]
mod session_node_options_test;
#[cfg(test)]
#[path = "session_resize_settle_test.rs"]
mod session_resize_settle_test;
#[cfg(test)]
#[path = "sessions_activity_test.rs"]
mod sessions_activity_test;
