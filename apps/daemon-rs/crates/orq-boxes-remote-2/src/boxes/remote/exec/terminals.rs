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
use super::env::{box_tooling_env, tooling_for};
use super::run::{BoxRunError, BoxRunErrorCode, BoxRunOptions, is_link_lost, run_in_box, wait_spawned};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AgentEventRequest, BoxDetachSpec, BoxNoParams, BoxOs, BoxProcReleaseParams, BoxPtySpec, BoxSysInfo, CreateSessionRequest, RegistryEntry, RegistryKind,
    SessionActivity, SessionStatus, SessionSummary, box_methods, host_to_box_path,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxHub, BoxProcess, BoxProcessExt, BoxRegistry, BoxToolingProvisioner, ProjectLocation,
};
use orq_config_3::config_pkg::{SessionRecord, SessionRecordKind};
use orq_root_5::tmux::{capture_args, history_limit_args, tmux_name};
use orq_root_6::ansi_activity::ActivityTracker;
use orq_root_6::sessions::{
    ISessionManager, RenameSessionOptions, SessionActivityChange, SessionClosed, SessionError, SessionIndexContributor, SessionLifecycle, SessionOutput,
    SessionRegistry,
};
use orq_root_6::terminal_history::TerminalOutputRing;
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, WriteFileOptions};
use rt::json::{Map, Value};
use rt::process::{SIGHUP, SIGKILL};
use rt::string_decoder::StringDecoder;
use rt::time::{now_ms, set_timeout};
use rt::{Deferred, Error, Promise, Result, crypto, date, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::{Rc, Weak};

/// The private tmux server box terminals use (`tmux -L`), apart from the box user's own.
pub const BOX_TMUX_SERVER: &str = "orquester";
/// How long a closed terminal's process gets after SIGHUP before SIGKILL.
const CLOSE_GRACE_MS: i64 = 5_000;
/// Recoveries in a row (a reattach that errors again) before a terminal is given up as lost.
const MAX_RECOVERIES: u32 = 3;
/// How often a `has-session` that was cut off is asked while the link is up.
const MAX_TMUX_ASKS: u32 = 3;
/// How long after a failed re-join over a link that stays up the next one is tried.
const REJOIN_RETRY_MS: i64 = 30_000;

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
    /// Another reattach was asked for while one was under way.
    reattach_again: Cell<bool>,
    recoveries: Cell<u32>,
}
impl BoxTerminal {
    fn status(&self) -> SessionStatus {
        self.summary.borrow().status
    }
    fn running(&self) -> bool {
        self.status() == SessionStatus::Running
    }
    /// `session.proc === proc`.
    fn runs(&self, proc: &Weak<dyn BoxProcess>) -> bool {
        self.proc.borrow().as_ref().is_some_and(|own| std::ptr::addr_eq(Rc::as_ptr(own), proc.as_ptr()))
    }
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

/// The pending kills read from `pending_kills_file` (a missing or unreadable file: none).
fn read_pending_kills(file: Option<&str>) -> IndexMap<String, IndexSet<String>> {
    let mut out: IndexMap<String, IndexSet<String>> = IndexMap::new();
    let Some(file) = file.filter(|file| !file.is_empty()) else { return out };
    let Ok(parsed) = rt::fs::sync::read_file_to_string(file).and_then(|text| rt::json::parse(&text)) else { return out };
    let Some(kills) = parsed.get("kills").and_then(Value::as_array) else { return out };
    for entry in kills {
        let field = |name: &str| entry.get(name).and_then(Value::as_str).filter(|text| !text.is_empty());
        let (Some(box_id), Some(proc_id)) = (field("boxId"), field("procId")) else { continue };
        out.entry(box_id.to_owned()).or_default().insert(proc_id.to_owned());
    }
    out
}

/// A terminal's cwd in the box: a host-form path is mapped, a box path (the home default) kept.
fn box_cwd(connection: &dyn BoxConnection, cwd: &str) -> Result<String> {
    if cwd.starts_with('/') { host_to_box_path(&connection.paths(), cwd) } else { Ok(cwd.to_owned()) }
}

/// argv of the tmux client on the terminals' private server.
fn tmux_args(args: &[&str]) -> Vec<String> {
    ["-L", BOX_TMUX_SERVER].iter().chain(args).map(|arg| (*arg).to_owned()).collect()
}

/// Options of a tmux command in the box.
fn tmux_options() -> BoxRunOptions {
    BoxRunOptions { timeout: Some(15_000), ..Default::default() }
}

/// `{ ...meta }` of a log line.
fn meta<const N: usize>(fields: [(&str, &str); N]) -> Map<String, Value> {
    fields.into_iter().map(|(name, value)| (name.to_owned(), value.into())).collect()
}

/// argv of a terminal's process in the box (`sys`: the connection's).
pub fn box_shell_command(sys: &BoxSysInfo, options: &BoxShellOptions) -> BoxShellCommand {
    if sys.tmux {
        // On a running tmux server a NEW session gets the server's global env plus `-e`, not the client's env, so the launch env goes
        // in as `-e` too (none of it is secret; SSH_AUTH_SOCK reaches the session through tmux's default `update-environment`). `-A`
        // attaches instead when the session already exists (a client restarted after `orq-agent` came back). The history limit in
        // front is the host's (`history_limit_args`).
        let mut args = tmux_args(&[]);
        args.extend(history_limit_args());
        let (cols, rows) = (options.cols.to_string(), options.rows.to_string());
        args.extend(["new-session", "-A", "-s", &tmux_name(&options.id), "-x", &cols, "-y", &rows, "-c", &options.cwd].map(str::to_owned));
        for (key, value) in options.env.iter().filter(|(_, value)| !value.contains('\n')) {
            args.extend(["-e".to_owned(), format!("{key}={value}")]);
        }
        return BoxShellCommand { command: "tmux".into(), args };
    }
    let login = if sys.os == BoxOs::Win32 { "-NoLogo" } else { "-l" };
    BoxShellCommand { command: sys.shell.clone(), args: vec![login.to_owned()] }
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
        let closed_away = read_pending_kills(deps.pending_kills_file.as_deref());
        let owed: Vec<String> = closed_away.keys().cloned().collect();
        let this = Rc::new(Self {
            lifecycle: SessionLifecycle::default(),
            sessions: RefCell::default(),
            closed_away: RefCell::new(closed_away),
            ending: RefCell::default(),
            save_queue: RefCell::new(Promise::resolved(())),
            persist: RefCell::new(Rc::new(|| ())),
            shutting_down: Cell::new(false),
            unsubscribe: RefCell::default(),
            deps,
        });
        let me = Rc::downgrade(&this);
        let links = this.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
            let Some(this) = me.upgrade() else { return };
            if connected {
                let box_id = box_id.to_owned();
                rt::spawn(async move { this.on_box_connected(&box_id).await }).detach();
            } else {
                this.on_box_disconnected(box_id);
            }
        }));
        let me = Rc::downgrade(&this);
        let records = this.deps.registry.on_change(Rc::new(move |box_id| {
            if let Some(this) = me.upgrade() {
                this.on_box_changed(box_id);
            }
        }));
        this.unsubscribe.replace(vec![links, records]);
        for box_id in owed {
            if this.connection(&box_id).is_some() {
                this.end_closed_away_soon(&box_id);
            }
        }
        this
    }
    /// The box's link, while it is up.
    fn connection(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.deps.hub.get(box_id).filter(|connection| connection.connected())
    }
    fn warn<const N: usize>(&self, message: &str, fields: [(&str, &str); N]) {
        if let Some(warn) = &self.deps.logger {
            warn(message, &meta(fields));
        }
    }
    fn persist_now(&self) {
        let persist = self.persist.borrow().clone();
        persist();
    }
    fn session(&self, id: &str) -> Option<Rc<BoxTerminal>> {
        self.sessions.borrow().get(id).cloned()
    }
    fn all(&self) -> Vec<Rc<BoxTerminal>> {
        self.sessions.borrow().values().cloned().collect()
    }
    /// `this.sessions.get(session.id) === session`.
    fn owns(&self, session: &Rc<BoxTerminal>) -> bool {
        self.sessions.borrow().get(&session.id).is_some_and(|own| Rc::ptr_eq(own, session))
    }

    /// Remember (or forget) that a closed terminal's shell is still owed an end.
    fn mark_closed_away(&self, box_id: &str, proc_id: &str, owed: bool) {
        {
            let mut closed_away = self.closed_away.borrow_mut();
            if owed == closed_away.get(box_id).is_some_and(|set| set.contains(proc_id)) {
                return;
            }
            if owed {
                closed_away.entry(box_id.to_owned()).or_default().insert(proc_id.to_owned());
            } else if let Some(set) = closed_away.get_mut(box_id) {
                set.shift_remove(proc_id);
                if set.is_empty() {
                    closed_away.shift_remove(box_id);
                }
            }
        }
        self.save_closed_away();
    }
    /// Write the pending kills (atomically, in order); a failed write is logged and the memory copy stays.
    fn save_closed_away(&self) {
        let Some(file) = self.deps.pending_kills_file.clone().filter(|file| !file.is_empty()) else { return };
        let kills: Vec<Value> = self
            .closed_away
            .borrow()
            .iter()
            .flat_map(|(box_id, proc_ids)| proc_ids.iter().map(move |proc_id| json!({ "boxId": box_id, "procId": proc_id })))
            .collect();
        let text = format!("{}\n", rt::json::stringify_pretty(&json!({ "version": 1, "kills": kills }), 2));
        let (before, logger) = (self.save_queue.borrow().clone(), self.deps.logger.clone());
        let saving = rt::spawn(async move {
            before.await;
            let saved: Result<()> = async {
                rt::fs::mkdir(&rt::path::dirname(&file), MkdirOptions::RECURSIVE.mode(0o700)).await?;
                let tmp = format!("{file}.{}.{}.tmp", rt::process::pid(), crypto::random_uuid());
                rt::fs::write_file_with(&tmp, text, WriteFileOptions::new().mode(0o600)).await?;
                rt::fs::rename(&tmp, &file).await
            }
            .await;
            if let (Err(error), Some(warn)) = (saved, logger) {
                warn("box terminal pending kills could not be saved", &meta([("error", error.message())]));
            }
        });
        self.save_queue.replace(saving);
    }
    /// A shell still to be ended: now if the box is there, else on its next connect.
    fn owe_end(self: &Rc<Self>, box_id: &str, proc_id: &str) {
        self.mark_closed_away(box_id, proc_id, true);
        if self.connection(box_id).is_some() {
            self.end_closed_away_soon(box_id);
        }
    }
    /// `void this.endClosedAway(boxId)`.
    fn end_closed_away_soon(self: &Rc<Self>, box_id: &str) {
        let (this, box_id) = (self.clone(), box_id.to_owned());
        rt::spawn(async move { this.end_closed_away(&box_id).await }).detach();
    }
    /// End the shells of a box's terminals closed while it was away; each is forgotten once ended.
    async fn end_closed_away(self: &Rc<Self>, box_id: &str) {
        let away: Option<Vec<String>> = self.closed_away.borrow().get(box_id).map(|away| away.iter().cloned().collect());
        let (Some(away), Some(connection)) = (away, self.connection(box_id)) else { return };
        rt::promise::all_settled(away.into_iter().map(|proc_id| {
            let (this, connection, box_id) = (self.clone(), connection.clone(), box_id.to_owned());
            async move {
                if !this.ending.borrow_mut().insert(proc_id.clone()) {
                    return;
                }
                if this.terminate(&connection, &proc_id, None).await {
                    this.mark_closed_away(&box_id, &proc_id, false);
                }
                this.ending.borrow_mut().shift_remove(&proc_id);
            }
        }))
        .await;
    }

    /// Pending kills: box id → procIds (tests).
    pub fn pending_kills(&self) -> IndexMap<String, Vec<String>> {
        self.closed_away.borrow().iter().map(|(box_id, proc_ids)| (box_id.clone(), proc_ids.iter().cloned().collect())).collect()
    }
    /// Resolves once every pending-kills write queued so far is on disk (tests).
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
        if let Some(box_id) = req.box_id.as_ref().filter(|box_id| !box_id.is_empty()) {
            return Some(box_id.clone());
        }
        let path = [&req.project_path, &req.cwd].into_iter().flatten().find(|path| !path.is_empty())?;
        match self.deps.registry.locate(path) {
            ProjectLocation::Box { box_id, .. } => Some(box_id),
            ProjectLocation::Host => None,
        }
    }
    /// Open a shell in the box. `entry`: the request's registry entry, `None` when there is none. Every failure is a `SessionError`.
    pub async fn create(self: &Rc<Self>, req: &CreateSessionRequest, entry: Option<&RegistryEntry>, order: i64, box_id: &str) -> Result<SessionSummary> {
        let Some(record) = self.deps.registry.get(box_id) else {
            return Err(SessionError::new(format!("There is no box \"{box_id}\".")).into());
        };
        if record.state == "destroyed" {
            return Err(SessionError::new("This box was destroyed; it has no terminal to open.").into());
        }
        let Some(entry) = entry.filter(|entry| entry.enabled) else {
            return Err(SessionError::new(format!("Registry entry \"{}\" is not available.", req.ref_id)).into());
        };
        if entry.kind != RegistryKind::Shell {
            return Err(SessionError::new(format!(
                "{} can't run in a box. Box projects offer plain shells and agent chats; terminal agents, IDEs and other launchers run on this host only.",
                entry.name
            ))
            .into());
        }
        let Some(connection) = self.connection(box_id) else {
            return Err(SessionError::new("The box is not connected right now. Try again once it is back.").into());
        };

        let id = crypto::random_uuid();
        let text = |field: &Option<String>| field.clone().filter(|text| !text.is_empty());
        let home = connection.sys().home.clone();
        // An explicit box (a temporary box's "Watch") starts in the box user's home; a project terminal in its project, as on the host.
        let start = if text(&req.box_id).is_some() { Some(home.clone()).filter(|home| !home.is_empty()) } else { text(&req.project_path) };
        let summary = SessionSummary {
            id: id.clone(),
            kind: RegistryKind::Shell,
            ref_id: entry.id.clone(),
            title: text(&req.title).unwrap_or_else(|| entry.name.clone()),
            project_path: req.project_path.clone().unwrap_or_default(),
            cwd: text(&req.cwd).or(start).unwrap_or(home),
            cols: req.cols.filter(|cols| *cols > 0).unwrap_or(80),
            rows: req.rows.filter(|rows| *rows > 0).unwrap_or(24),
            status: SessionStatus::Running,
            order,
            created_at: date::now_iso(),
            box_id: Some(box_id.to_owned()),
            ..Default::default()
        };
        let session = self.new_terminal(summary);
        session.offset_known.set(true);
        self.sessions.borrow_mut().insert(id.clone(), session.clone());
        let spawned = match self.spawn(&session, &connection).await {
            Ok(false) => Err(Error::new("The terminal was closed before its shell started.")),
            spawned => spawned,
        };
        if let Err(error) = spawned {
            self.sessions.borrow_mut().shift_remove(&id);
            session.tracker.dispose();
            // The box may run the shell all the same: it is owed an end like a tab closed while away.
            if is_link_lost(&error) {
                self.owe_end(box_id, &id);
            }
            return Err(SessionError::new(format!("Could not start a shell in the box: {}", error.message())).into());
        }
        // Typed like a keystroke, as on the host: it queues in the box PTY until the shell reads.
        let initial = req.initial_command.as_deref().map(str16::trim).filter(|initial| !initial.is_empty());
        if let Some(initial) = initial {
            self.input(&id, &format!("{initial}\n"));
        }
        self.lifecycle.created.emit(&self.with_activity(&session));
        self.persist_now();
        Ok(self.with_activity(&session))
    }
    fn new_terminal(&self, summary: SessionSummary) -> Rc<BoxTerminal> {
        let (activities, id, kind) = (self.lifecycle.activity.clone(), summary.id.clone(), summary.kind);
        let tracker = ActivityTracker::new(Some(Rc::new(move |tracker, activity, cause| {
            activities.emit(&SessionActivityChange { id: id.clone(), activity, cause, has_hook_source: tracker.has_hook_source(), kind });
        })));
        Rc::new(BoxTerminal {
            id: summary.id.clone(),
            box_id: summary.box_id.clone().unwrap_or_default(),
            summary: RefCell::new(summary),
            proc: RefCell::default(),
            offset: Cell::new(0),
            offset_known: Cell::new(false),
            buffer: RefCell::new(TerminalOutputRing::new()),
            tracker,
            output: Emitter::new(),
            exit: Emitter::new(),
            reattaching: Cell::new(false),
            reattach_again: Cell::new(false),
            recoveries: Cell::new(0),
        })
    }

    /// Whether the tab is still there, running, and the daemon is not shutting down: ask again after every await.
    fn is_open(&self, session: &Rc<BoxTerminal>) -> bool {
        !self.shutting_down.get() && self.owns(session) && session.running()
    }

    /// Start (or, for tmux, re-join) the terminal's process under its procId. False when the tab was closed meanwhile: no shell is
    /// left behind.
    async fn spawn(self: &Rc<Self>, session: &Rc<BoxTerminal>, connection: &Rc<dyn BoxConnection>) -> Result<bool> {
        let (cols, rows) = {
            let summary = session.summary.borrow();
            (summary.cols, summary.rows)
        };
        let mut env = IndexMap::from([("TERM", "xterm-256color"), ("COLORTERM", "truecolor")].map(|(name, value)| (name.to_owned(), value.to_owned())));
        env.extend(box_tooling_env(connection, &tooling_for(self.deps.tooling.as_deref(), &session.box_id)).await?);
        if !self.is_open(session) {
            return Ok(false);
        }
        let cwd = box_cwd(&**connection, &session.summary.borrow().cwd)?;
        let options = BoxShellOptions { id: session.id.clone(), cwd, cols, rows, env };
        let BoxShellCommand { command, args } = box_shell_command(&connection.sys(), &options);
        let proc = connection.exec(BoxExecOptions {
            command,
            args,
            cwd: Some(options.cwd),
            env: Some(options.env),
            pty: Some(BoxPtySpec { cols, rows, term: Some("xterm-256color".into()) }),
            detach: Some(BoxDetachSpec { proc_id: session.id.clone(), buffer_bytes: None }),
            ..Default::default()
        })?;
        let (this, terminal, link, running) = (self.clone(), session.clone(), connection.clone(), proc.clone());
        let wired = Rc::new(Cell::new(false));
        let joined = wired.clone();
        wait_spawned(&*proc, move || {
            if !this.owns(&terminal) {
                return this.end_shell_soon(&link, &terminal, Some(running));
            }
            joined.set(true);
            this.wire(&terminal, running, 0);
        })
        .await?;
        Ok(wired.get())
    }

    /// The process's listeners hold neither it nor the terminal.
    fn wire(self: &Rc<Self>, session: &Rc<BoxTerminal>, proc: Rc<dyn BoxProcess>, start_offset: i64) {
        let own = Rc::downgrade(&proc);
        session.proc.replace(Some(proc.clone()));
        // A reattach that led here is over: the stream may already fail and need another.
        session.reattaching.set(false);
        session.offset.set(start_offset);
        let decoder = Rc::new(RefCell::new(StringDecoder::new()));
        for stream in [proc.stdout(), proc.stderr()] {
            let (me, terminal, own, decoder) = (Rc::downgrade(self), Rc::downgrade(session), own.clone(), decoder.clone());
            stream.on_data(move |chunk| {
                let (Some(this), Some(session)) = (me.upgrade(), terminal.upgrade()) else { return };
                if !this.owns(&session) || !session.runs(&own) {
                    return;
                }
                session.offset.set(session.offset.get() + chunk.len() as i64);
                session.recoveries.set(0);
                let data = decoder.borrow_mut().write(chunk);
                if data.is_empty() {
                    return;
                }
                session.buffer.borrow_mut().append(&data);
                session.tracker.note_output(&data, None);
                session.output.emit(&data);
                // The merged "output" feeds the project's dev-server URL suggestions: only a shell in the project's OWN box speaks for
                // it (a temporary box's "Watch" tab sits in a host project).
                if this.is_project_box(&session) {
                    this.lifecycle.output.emit(&SessionOutput { id: session.id.clone(), data });
                }
            });
        }
        // A write racing the process's end; the exit (or detach) says what happened.
        proc.stdin().on_error(|_| ());
        let (me, terminal, ended) = (Rc::downgrade(self), Rc::downgrade(session), own.clone());
        proc.on_exit(move |code, _| {
            let (Some(this), Some(session)) = (me.upgrade(), terminal.upgrade()) else { return };
            let ended = ended.clone();
            rt::spawn(async move { this.on_process_exit(&session, &ended, code).await }).detach();
        });
        let (terminal, gone) = (Rc::downgrade(session), own.clone());
        proc.on_detached(move || {
            // The link dropped; the process keeps running in the box. Reattached on reconnect.
            if let Some(session) = terminal.upgrade()
                && session.runs(&gone)
            {
                session.proc.take();
            }
        });
        let (me, terminal) = (Rc::downgrade(self), Rc::downgrade(session));
        proc.on_error(move |error| {
            let (Some(this), Some(session)) = (me.upgrade(), terminal.upgrade()) else { return };
            if !session.runs(&own) {
                return;
            }
            session.proc.take();
            this.warn("box terminal stream failed", [("sessionId", &session.id), ("boxId", &session.box_id), ("error", error.message())]);
            if !this.owns(&session) || this.shutting_down.get() {
                return;
            }
            session.recoveries.set(session.recoveries.get() + 1);
            if session.recoveries.get() > MAX_RECOVERIES {
                this.mark_exited(&session, None);
                return;
            }
            this.reattach_soon(&session);
        });
    }

    fn is_project_box(&self, session: &BoxTerminal) -> bool {
        let project_path = session.summary.borrow().project_path.clone();
        if project_path.is_empty() {
            return false;
        }
        matches!(self.deps.registry.locate(&project_path), ProjectLocation::Box { box_id, .. } if box_id == session.box_id)
    }

    async fn on_process_exit(self: &Rc<Self>, session: &Rc<BoxTerminal>, proc: &Weak<dyn BoxProcess>, code: Option<i64>) {
        if !session.runs(proc) {
            return;
        }
        session.proc.take();
        if !self.is_open(session) {
            return;
        }
        // A tmux client ending while its tmux session lives (detached with prefix-d, killed) is not the shell ending: a new client
        // re-joins it, as the tab still shows that shell.
        if let Some(connection) = self.connection(&session.box_id)
            && connection.sys().tmux
        {
            let rejoined = async {
                let alive = tmux_alive(&connection, &session.id).await?;
                if alive && self.is_open(session) {
                    let _ = release(&connection, &session.id).await;
                    self.spawn(session, &connection).await?;
                }
                Ok::<_, Error>(alive)
            };
            match rejoined.await {
                Ok(true) => return,
                Ok(false) => {}
                // Its shell may be alive in its tmux session: the tab stays running and is joined again.
                Err(error) => {
                    let fields = [("sessionId", session.id.as_str()), ("boxId", &session.box_id), ("error", error.message())];
                    self.warn("box terminal could not re-join its tmux session", fields);
                    if is_link_lost(&error) {
                        self.reattach_soon(session);
                    } else {
                        self.reattach_later(session);
                    }
                    return;
                }
            }
            if !self.is_open(session) {
                return;
            }
        }
        self.mark_exited(session, code);
    }

    fn mark_exited(&self, session: &Rc<BoxTerminal>, code: Option<i64>) {
        if !session.running() {
            return;
        }
        let exit_code = code.unwrap_or(1);
        {
            let mut summary = session.summary.borrow_mut();
            summary.status = SessionStatus::Exited;
            summary.exit_code = Some(exit_code);
        }
        session.proc.take();
        session.exit.emit(&exit_code);
        self.lifecycle.exited.emit(&self.with_activity(session));
        session.tracker.note_exit(None);
        session.tracker.dispose();
        self.persist_now();
        if let Some(connection) = self.connection(&session.box_id) {
            let id = session.id.clone();
            rt::spawn(async move { _ = release(&connection, &id).await }).detach();
        }
    }

    /// `void this.reattach(session)`.
    fn reattach_soon(self: &Rc<Self>, session: &Rc<BoxTerminal>) {
        let (this, session) = (self.clone(), session.clone());
        rt::spawn(async move { this.reattach(&session).await }).detach();
    }
    fn reattach_later(self: &Rc<Self>, session: &Rc<BoxTerminal>) {
        let (this, session) = (Rc::downgrade(self), Rc::downgrade(session));
        set_timeout(REJOIN_RETRY_MS, move || {
            if let (Some(this), Some(session)) = (this.upgrade(), session.upgrade())
                && this.is_open(&session)
            {
                this.reattach_soon(&session);
            }
        });
    }
    /// Re-establish a running terminal's stream after a reconnect or a restart (see the module doc).
    async fn reattach(self: &Rc<Self>, session: &Rc<BoxTerminal>) {
        if session.proc.borrow().is_some() || !session.running() {
            return;
        }
        if session.reattaching.get() {
            // The one under way may be failing with a link that is gone: it starts over.
            session.reattach_again.set(true);
            return;
        }
        let Some(connection) = self.connection(&session.box_id) else { return };
        session.reattaching.set(true);
        session.reattach_again.set(false);
        match self.try_reattach(session, &connection).await {
            // Over since `wire`: another reattach may run by now.
            Ok(true) => return,
            Ok(false) => {}
            // Stays running; the next connect tries again, or the retry when the link stayed up.
            Err(error) => {
                self.warn("box terminal reattach failed", [("sessionId", &session.id), ("boxId", &session.box_id), ("error", error.message())]);
                if !is_link_lost(&error) {
                    self.reattach_later(session);
                }
            }
        }
        session.reattaching.set(false);
        if session.reattach_again.get() {
            self.reattach_soon(session);
        }
    }
    /// True once the terminal's stream is wired again.
    async fn try_reattach(self: &Rc<Self>, session: &Rc<BoxTerminal>, connection: &Rc<dyn BoxConnection>) -> Result<bool> {
        let id = &session.id;
        let listed = connection.request(box_methods::ProcList, BoxNoParams {}, Default::default()).await.ok();
        if !self.is_open(session) {
            return Ok(false);
        }
        // A process a restarted orq-agent lost (stopped, its output gone) cannot be attached: as if it were not listed.
        let fresh = listed.is_some();
        let procs = listed.unwrap_or_else(|| connection.detached_procs());
        if let Some(info) = procs.iter().find(|proc| proc.proc_id == *id && proc.lost.is_none()) {
            let known = session.offset_known.get();
            let start = if known { session.offset.get().max(info.buffer_start) } else { info.buffer_start };
            // After a restart the hot ring is rebuilt from the box's buffer.
            if !known {
                session.buffer.borrow_mut().clear();
            }
            let proc = connection.attach(id, start)?;
            let (this, terminal, running) = (self.clone(), session.clone(), proc.clone());
            let wired = Rc::new(Cell::new(false));
            let rewired = wired.clone();
            wait_spawned(&*proc, move || {
                if !this.owns(&terminal) {
                    running.kill(Some(SIGHUP));
                    return;
                }
                rewired.set(true);
                terminal.offset_known.set(true);
                this.wire(&terminal, running.clone(), start);
                // The tab may have been resized while the stream was gone (the resize then reached no process): the PTY gets the
                // tab's size again.
                let (cols, rows) = {
                    let summary = terminal.summary.borrow();
                    (summary.cols, summary.rows)
                };
                running.resize(cols, rows);
            })
            .await?;
            return Ok(wired.get());
        }
        if !fresh {
            // The list of the last hello does not name a process started since.
            return Err(Error::new("The box's processes could not be listed."));
        }
        if connection.sys().tmux {
            let alive = tmux_alive(connection, id).await?;
            if !self.is_open(session) {
                return Ok(false);
            }
            if alive {
                return self.spawn(session, connection).await;
            }
        }
        // Its shell ended while nobody watched (or the box restarted without tmux).
        self.mark_exited(session, None);
        Ok(false)
    }

    async fn on_box_connected(self: &Rc<Self>, box_id: &str) {
        self.end_closed_away_soon(box_id);
        for session in self.all() {
            if session.box_id == box_id {
                self.reattach(&session).await;
            }
        }
    }
    /// The link dropped: every stream of that box is gone (its processes are not).
    fn on_box_disconnected(&self, box_id: &str) {
        for session in self.all() {
            if session.box_id == box_id {
                session.proc.take();
            }
        }
    }
    fn on_box_changed(&self, box_id: &str) {
        if self.deps.registry.get(box_id).is_some_and(|record| record.state != "destroyed") {
            return;
        }
        // A destroyed box takes its shells with it: the tabs show them as ended.
        for session in self.all() {
            if session.box_id == box_id {
                self.mark_exited(&session, None);
            }
        }
        let forgotten = self.closed_away.borrow_mut().shift_remove(box_id);
        if forgotten.is_some() {
            self.save_closed_away();
        }
    }

    /// End a closed terminal's shell in the background; one that cannot be ended (the link dropped mid-way) is owed like one closed
    /// while away.
    fn end_shell_soon(self: &Rc<Self>, connection: &Rc<dyn BoxConnection>, session: &Rc<BoxTerminal>, proc: Option<Rc<dyn BoxProcess>>) {
        let (this, connection, session) = (self.clone(), connection.clone(), session.clone());
        rt::spawn(async move {
            if !this.terminate(&connection, &session.id, proc).await {
                this.owe_end(&session.box_id, &session.id);
            }
        })
        .detach();
    }

    /// End a terminal's processes in the box: the process (SIGHUP, SIGKILL after a grace), then its tmux session (a client that was
    /// still starting may create it until it ended), then its release. True once nothing of it is left in the box.
    async fn terminate(&self, connection: &Rc<dyn BoxConnection>, proc_id: &str, proc: Option<Rc<dyn BoxProcess>>) -> bool {
        match try_terminate(connection, proc_id, proc).await {
            Ok(()) => true,
            Err(error) => {
                self.warn("box terminal close did not finish", [("procId", proc_id), ("error", error.message())]);
                false
            }
        }
    }
    fn with_activity(&self, session: &BoxTerminal) -> SessionSummary {
        let mut summary = session.summary.borrow().clone();
        if summary.status == SessionStatus::Running {
            summary.activity = Some(session.tracker.snapshot());
        }
        summary
    }

    /// Every box terminal, or a project's.
    pub fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        let all = self.all().into_iter().map(|session| self.with_activity(&session));
        all.filter(|summary| project_path.is_none_or(|path| summary.project_path == path)).collect()
    }
    pub fn get(&self, id: &str) -> Option<SessionSummary> {
        self.session(id).map(|session| self.with_activity(&session))
    }
    /// Durable scrollback: the in-box tmux pane when there is one, else the hot ring. "" for an unknown id.
    pub async fn scrollback(&self, id: &str) -> String {
        let Some(session) = self.session(id) else { return String::new() };
        let connection = self.connection(&session.box_id).filter(|connection| session.running() && connection.sys().tmux);
        if let Some(connection) = connection {
            // An error: fall back to the hot ring.
            match capture(&connection, id).await {
                Ok(captured) if !captured.is_empty() => return captured,
                _ => {}
            }
        }
        session.buffer.borrow_mut().value()
    }
    pub fn activity(&self, id: &str) -> Option<SessionActivity> {
        self.session(id).map(|session| session.tracker.snapshot())
    }
    pub fn input(&self, id: &str, data: &str) {
        let Some(session) = self.session(id) else { return };
        session.tracker.note_input(Some(now_ms()));
        // Best effort, as on the host: the stream can be freshly gone.
        let proc = session.proc.borrow().clone();
        if let Some(proc) = proc {
            proc.stdin().write(data);
        }
    }
    pub fn resize(&self, id: &str, cols: i64, rows: i64) {
        let Some(session) = self.session(id).filter(|_| cols > 0 && rows > 0) else { return };
        let proc = session.proc.borrow().clone();
        if let Some(proc) = proc {
            proc.resize(cols, rows);
        }
        {
            let mut summary = session.summary.borrow_mut();
            if (summary.cols, summary.rows) == (cols, rows) {
                return;
            }
            (summary.cols, summary.rows) = (cols, rows);
        }
        self.persist_now();
    }
    /// `fallback`: the title when `title` is blank.
    pub fn rename(&self, id: &str, title: &str, fallback: &str) -> Option<SessionSummary> {
        let session = self.session(id)?;
        let trimmed = str16::trim(title);
        session.summary.borrow_mut().title = if trimmed.is_empty() { fallback } else { trimmed }.to_owned();
        self.lifecycle.updated.emit(&self.with_activity(&session));
        self.persist_now();
        Some(self.with_activity(&session))
    }
    /// Apply the tab order of the ids this manager owns; true when one moved.
    pub fn reorder(&self, project_path: &str, ids: &[String]) -> bool {
        let mut changed = false;
        for (index, id) in ids.iter().enumerate() {
            let Some(session) = self.session(id) else { continue };
            {
                let mut summary = session.summary.borrow_mut();
                if summary.project_path != project_path || summary.order == index as i64 {
                    continue;
                }
                summary.order = index as i64;
            }
            self.lifecycle.updated.emit(&self.with_activity(&session));
            changed = true;
        }
        if changed {
            self.persist_now();
        }
        changed
    }
    /// Drop the tab and end its shell in the background (owed when the box is away). False for an unknown id.
    pub fn close(self: &Rc<Self>, id: &str) -> bool {
        let Some(session) = self.sessions.borrow_mut().shift_remove(id) else { return false };
        session.tracker.dispose();
        self.lifecycle.closed.emit(&SessionClosed { id: id.to_owned(), rolled_back: None });
        self.persist_now();
        let proc = session.proc.take();
        if !session.running() {
            return true;
        }
        let Some(connection) = self.connection(&session.box_id) else {
            self.mark_closed_away(&session.box_id, id, true);
            return true;
        };
        self.end_shell_soon(&connection, &session, proc);
        true
    }
    pub fn close_by_project_prefix(self: &Rc<Self>, prefix: &str) {
        let below = format!("{prefix}{}", rt::path::SEP);
        for session in self.all() {
            let project = session.summary.borrow().project_path.clone();
            if project == prefix || project.starts_with(&below) {
                self.close(&session.id);
            }
        }
    }
    /// Does nothing for an unknown id.
    pub fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        let Some(session) = self.session(id) else { return Subscription::new(|| ()) };
        let output = session.output.on(move |data| on_output(data));
        let exit = session.exit.on(move |code| on_exit(*code));
        Subscription::new(move || {
            output.off();
            exit.off();
        })
    }
    /// Daemon shutdown: leave every shell running in its box (the next boot reattaches).
    pub fn shutdown(&self) {
        self.shutting_down.set(true);
        for session in self.all() {
            session.proc.take();
        }
    }
    /// `sessions.json` records of the running box terminals.
    pub fn records(&self) -> Vec<SessionRecord> {
        let running = self.all().into_iter().filter(|session| session.running());
        running
            .map(|session| {
                let summary = session.summary.borrow().clone();
                SessionRecord {
                    id: summary.id,
                    title: summary.title,
                    order: summary.order,
                    project_path: summary.project_path,
                    ref_id: summary.ref_id,
                    // Every box terminal is a plain shell.
                    kind: SessionRecordKind::Shell,
                    cwd: summary.cwd,
                    created_at: summary.created_at,
                    account_id: None,
                    cols: Some(summary.cols),
                    rows: Some(summary.rows),
                    chat: None,
                    owner: None,
                    lineage: None,
                    box_id: summary.box_id,
                }
            })
            .collect()
    }
    /// Take over the box terminals read from `sessions.json` on boot; reattach the connected ones.
    pub fn adopt(self: &Rc<Self>, records: &[SessionRecord]) {
        for record in records {
            let Some(box_id) = record.box_id.as_deref().filter(|box_id| !box_id.is_empty() && !self.has(&record.id)) else { continue };
            if self.deps.registry.get(box_id).is_none_or(|known| known.state == "destroyed") {
                continue;
            }
            let session = self.new_terminal(SessionSummary {
                id: record.id.clone(),
                kind: RegistryKind::Shell,
                ref_id: record.ref_id.clone(),
                title: record.title.clone(),
                project_path: record.project_path.clone(),
                cwd: record.cwd.clone(),
                cols: record.cols.unwrap_or(80),
                rows: record.rows.unwrap_or(24),
                status: SessionStatus::Running,
                order: record.order,
                created_at: record.created_at.clone(),
                box_id: Some(box_id.to_owned()),
                ..Default::default()
            });
            self.sessions.borrow_mut().insert(record.id.clone(), session.clone());
            self.reattach_soon(&session);
        }
    }
    /// This manager's share of `sessions.json`, for [`compose_index_contributors`].
    pub fn index_contributor(self: &Rc<Self>) -> Rc<dyn SessionIndexContributor> {
        Rc::new(BoxIndexContributor(self.clone()))
    }
}

/// `connection.request("proc.release", { procId })`.
async fn release(connection: &Rc<dyn BoxConnection>, proc_id: &str) -> Result<()> {
    connection.request(box_methods::ProcRelease, BoxProcReleaseParams { proc_id: proc_id.to_owned() }, Default::default()).await.map(|_| ())
}

/// Whether a failed tmux command says there is no such session (an exit code, or no tmux at all); else it was cut off.
fn tmux_answered(error: &Error) -> bool {
    error.code() == Some("ENOENT") || error.downcast_ref::<BoxRunError>().is_some_and(|error| matches!(error.code, Some(BoxRunErrorCode::Exit(_))))
}

/// Whether the terminal's tmux session exists. A `has-session` cut off by the link or its timeout decides nothing: it is asked again
/// while the link is up, then it is an `Err`.
async fn tmux_alive(connection: &Rc<dyn BoxConnection>, id: &str) -> Result<bool> {
    let mut asked = 0;
    loop {
        match run_in_box(&**connection, "tmux", &tmux_args(&["has-session", "-t", &tmux_name(id)]), tmux_options()).await {
            Ok(_) => return Ok(true),
            Err(error) if tmux_answered(&error) => return Ok(false),
            Err(error) => {
                asked += 1;
                if !connection.connected() || asked >= MAX_TMUX_ASKS {
                    return Err(error);
                }
            }
        }
    }
}

async fn kill_tmux_session(connection: &Rc<dyn BoxConnection>, id: &str) -> Result<()> {
    if !connection.sys().tmux {
        return Ok(());
    }
    match run_in_box(&**connection, "tmux", &tmux_args(&["kill-session", "-t", &tmux_name(id)]), tmux_options()).await {
        Err(error) if !tmux_answered(&error) => Err(error),
        _ => Ok(()),
    }
}

/// The in-box pane of a terminal, framed as the host's `capture_pane` does (tmux.rs); "" when it holds nothing.
async fn capture(connection: &Rc<dyn BoxConnection>, id: &str) -> Result<String> {
    let name = tmux_name(id);
    let tmux = async |args: &[&str]| {
        let options = BoxRunOptions { max_buffer: Some(16 * 1024 * 1024), ..tmux_options() };
        run_in_box(&**connection, "tmux", &tmux_args(args), options).await.map(|ran| ran.stdout)
    };
    let alternate = str16::trim(&tmux(&["display-message", "-p", "-t", &name, "#{alternate_on}"]).await?) == "1";
    if alternate {
        return Ok(format!("\x1b[?1049h\x1b[H{}", tmux(&["capture-pane", "-p", "-e", "-t", &name]).await?));
    }
    let args = capture_args(&name);
    tmux(&args.iter().map(String::as_str).collect::<Vec<_>>()).await
}

/// [`BoxTerminalManager::terminate`].
async fn try_terminate(connection: &Rc<dyn BoxConnection>, proc_id: &str, proc: Option<Rc<dyn BoxProcess>>) -> Result<()> {
    let handle = match proc {
        Some(proc) => proc,
        None => {
            let procs = connection.request(box_methods::ProcList, BoxNoParams {}, Default::default()).await?;
            let info = procs.iter().find(|entry| entry.proc_id == proc_id);
            match info {
                Some(info) if info.running => connection.attach(proc_id, info.output_bytes)?,
                _ => {
                    kill_tmux_session(connection, proc_id).await?;
                    return if info.is_some() { release(connection, proc_id).await } else { Ok(()) };
                }
            }
        }
    };
    let ended: Deferred<()> = Deferred::new();
    if handle.exit_code().is_some() || handle.signal_code().is_some() {
        ended.resolve(());
    } else {
        let end = || {
            let ended = ended.clone();
            move || _ = ended.resolve(())
        };
        let (exited, detached, failed) = (end(), end(), end());
        handle.once_exit(move |_, _| exited());
        handle.on_detached(detached);
        handle.once_error(move |_: &Error| failed());
    }
    handle.kill(Some(SIGHUP));
    let killed = handle.clone();
    let grace = set_timeout(CLOSE_GRACE_MS, move || _ = killed.kill(Some(SIGKILL))).unref();
    ended.promise().await;
    grace.clear();
    kill_tmux_session(connection, proc_id).await?;
    // Still running (the link dropped mid-close): the release answers BUSY and this is retried.
    release(connection, proc_id).await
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
        let lifecycle = SessionLifecycle::default();
        for from in [host.lifecycle(), &box_.lifecycle] {
            let to = lifecycle.clone();
            from.created.on(move |summary| _ = to.created.emit(summary));
            let to = lifecycle.clone();
            from.exited.on(move |summary| _ = to.exited.emit(summary));
            let to = lifecycle.clone();
            from.updated.on(move |summary| _ = to.updated.emit(summary));
            let to = lifecycle.clone();
            from.closed.on(move |closed| _ = to.closed.emit(closed));
            let to = lifecycle.clone();
            from.activity.on(move |change| _ = to.activity.emit(change));
            let to = lifecycle.clone();
            from.output.on(move |output| _ = to.output.emit(output));
        }
        let index = host.clone();
        box_.set_persist(Rc::new(move || index.persist_index_now()));
        Rc::new(Self { lifecycle, host, box_, entries })
    }
}
#[async_trait(?Send)]
impl ISessionManager for BoxAwareSessionManager {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        let Some(box_id) = self.box_.target_box(&req) else { return self.host.create(req).await };
        let order = self.list(Some(req.project_path.as_deref().unwrap_or_default())).iter().fold(-1, |max, session| max.max(session.order)) + 1;
        self.box_.create(&req, self.entries.get(&req.ref_id).as_ref(), order, &box_id).await
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        let mut all = self.host.list(project_path);
        all.extend(self.box_.list(project_path));
        rt::sort::sort_by(&mut all, |a, b| match a.order.cmp(&b.order) {
            Ordering::Equal => rt::intl::locale_compare(&a.created_at, &b.created_at),
            order => order,
        });
        all
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.box_.get(id).or_else(|| self.host.get(id))
    }
    async fn scrollback(&self, id: &str) -> String {
        if self.box_.has(id) { self.box_.scrollback(id).await } else { self.host.scrollback(id).await }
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
        if !self.box_.has(id) {
            return self.host.rename(id, title, opts);
        }
        let ref_id = self.box_.get(id).map(|session| session.ref_id).unwrap_or_default();
        self.box_.rename(id, title, &self.entries.get(&ref_id).map_or(ref_id, |entry| entry.name))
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
    /// Box records come back through the host's reattach (the composed index contributor).
    async fn reattach(&self) -> Result<()> {
        self.host.reattach().await
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        // Box terminals are plain shells: they hold no account (and box sessions never refresh).
        self.host.live_account_ids()
    }
    fn unclaimed_panes(&self) -> Vec<String> {
        self.host.unclaimed_panes()
    }
    fn unclaimed_account_ids(&self) -> IndexSet<String> {
        self.host.unclaimed_account_ids()
    }
    async fn release_ended_panes(&self) {
        self.host.release_ended_panes().await;
    }
    fn persist_index_now(&self) {
        self.host.persist_index_now();
    }
}

#[cfg(test)]
#[path = "terminals_test.rs"]
mod terminals_test;
