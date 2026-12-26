//! Port of apps/daemon/src/boxes/temporary/tools.ts
//!
//! Temporary boxes for agent chats (Ephemeral AI VMs spec §13), the daemon side of the box MCP tools: the ownership rule, and
//! every operation the tools reach through `DaemonApi` and the temporary-box routes (`routes.rs`).
//!
//! - **Ownership, enforced here.** A request carrying an agent principal reaches only the boxes its chat created
//!   (`BoxSummary.thread_id`); another chat's box, a project box and an unknown id all read the same `BOX_NOT_FOUND`. A person
//!   (no principal) reaches every temporary box; an external MCP client none.
//! - **The box service is injected late** ([`TemporaryBoxTools::connect`]): until it is, every operation answers
//!   `BOXES_DISABLED`, and the box tools are not advertised to chats.
//! - **Files are streamed**: a file as its bytes, a directory as a tar stream made and unpacked by the host's `tar`; host paths
//!   are checked against the calling chat's project after realpath. A download never writes git metadata (a `.git` path, a git
//!   directory or one entry short of one, or a directory carrying either): its config or hooks would run on the host. A box
//!   project's files live in its own box, so they are relayed through the daemon (project box ⇄ daemon ⇄ temporary box) with the
//!   same rules, checked by the project box's file system ([`BoxProjectFs`]): the tar is made by the project box's `tar` and
//!   unpacked by its `write_tar`.
//! - **Background jobs** run detached in the box (they survive link drops; the output is followed again from the offset last seen
//!   when the box reconnects) and their output tail is kept here.
//! - **Port forwards reach where the chat runs**: a host loopback port for a host project; for a box project, a listener in its
//!   own box (`project_forwards.rs`), plus a host port while its Browser tab runs on the host. A forward that could not be
//!   reached is refused, not returned.
//! - **Lifetime.** A closed chat's boxes are destroyed (`chat-closed`, [`TemporaryBoxTools::chat_closed`]); a box that goes away
//!   for any reason has its forwards closed and its jobs forgotten.
//!
//! Waits are event-driven (box changes, process events) and bounded by deadlines on the injected clock; nothing here sleeps.
//! Nothing here logs a command, an output or a path's contents.
use super::contract::{
    BoxChatFile, BoxExecRequest, BoxExecResult, BoxForwardResult, BoxJobOutput, BoxOutputTail, BoxShell, BoxTransferRequest, BoxTransferResult,
    TemporaryBoxSsh, TemporaryBoxes,
};
use super::project_forwards::{ProjectBoxForward, ProjectBoxForwardOpener};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxOs, BoxSummary, BoxSysInfo, CallerPrincipal, TemporaryBoxDestroyReason};
use orq_boxes_1::boxes::contracts::{BoxHostForward, BoxHub, BoxRegistry};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::BoxProjectFs;
use orq_contracts_1::mcp::daemon_api_contract::DaemonRefusal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::stream::Bytes;
use rt::time::Timer;
use rt::{Promise, Result};
use serde_json::Value;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

// Limits

/// The tail of each foreground stream returned to the agent (the tool result is capped at 60 000 bytes).
pub const EXEC_STDOUT_TAIL_BYTES: usize = 24 * 1024;
pub const EXEC_STDERR_TAIL_BYTES: usize = 12 * 1024;
/// The tail of a background job's output kept on the host.
pub const JOB_OUTPUT_TAIL_BYTES: usize = 32 * 1024;
/// Running background jobs per box.
pub const MAX_RUNNING_JOBS_PER_BOX: usize = 16;
/// Open port forwards per box.
pub const MAX_FORWARDS_PER_BOX: usize = 16;
/// One download's size cap (a file's bytes or a directory's tar stream).
const BOX_DOWNLOAD_MAX_BYTES: i64 = 4 * 1024 * 1024 * 1024;
/// After SIGTERM (timeout, cancel), how long before SIGKILL.
pub const KILL_GRACE_MS: i64 = 5_000;
/// After the process exited, how long its output streams may take to end.
pub const OUTPUT_DRAIN_MS: i64 = 5_000;
/// How long a started process may take to report it spawned.
pub const SPAWN_REPORT_MS: i64 = 30_000;
/// Re-following a job after a daemon restart: how long its buffered output may take to replay.
pub const JOB_REPLAY_MS: i64 = 10_000;

// Outcomes

/// The `{ok: false}` case of a [`BoxOutcome`]: written for the agent, with the route's HTTP status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxRefusal {
    pub code: String,
    pub message: String,
    pub status: u16,
}
impl From<BoxRefusal> for DaemonRefusal {
    fn from(refusal: BoxRefusal) -> Self {
        DaemonRefusal::new(refusal.code, refusal.message)
    }
}

/// An answer or a refusal written for the agent (the `DaemonOutcome` shape, plus the route's HTTP status):
/// `outcome.map_err(DaemonRefusal::from)` is the `DaemonOutcome`. An operation that answers `rt::Result<BoxOutcome<T>>` may also
/// fail as TS's rejects: an unexpected error, never written for the agent.
pub type BoxOutcome<T> = std::result::Result<T, BoxRefusal>;

// Deps

/// What a [`TemporaryBoxClock`] hands out; only the clock that made it reads it.
pub type TemporaryBoxTimer = Rc<dyn Any>;

/// The timer source: injected so tests drive deadlines without sleeping.
pub trait TemporaryBoxClock {
    fn now(&self) -> i64;
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> TemporaryBoxTimer;
    /// A timer that ran, or was cleared before, is ignored.
    fn clear_timer(&self, handle: &TemporaryBoxTimer);
}

/// `rt::time`; its timers do not keep the daemon alive.
struct SystemClock;
impl TemporaryBoxClock for SystemClock {
    fn now(&self) -> i64 {
        rt::time::now_ms()
    }
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> TemporaryBoxTimer {
        Rc::new(rt::time::set_timeout(ms, f).unref())
    }
    fn clear_timer(&self, handle: &TemporaryBoxTimer) {
        if let Some(timer) = handle.downcast_ref::<Timer>() {
            timer.clear();
        }
    }
}

/// The constructor argument of [`TemporaryBoxTools`].
#[derive(Clone, Default)]
pub struct TemporaryBoxToolsDeps {
    /// `(thread_id)`: whether a chat is still open: a create that finishes after its chat closed is torn down.
    pub is_chat_open: Option<Rc<dyn Fn(&str) -> bool>>,
    /// Default: the system's.
    pub clock: Option<Rc<dyn TemporaryBoxClock>>,
    /// Default: `random_uuid`.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// What the box service hands [`TemporaryBoxTools::connect`]: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct TemporaryBoxesConnection {
    pub boxes: Rc<dyn TemporaryBoxes>,
    /// Only `get` is used.
    pub hub: Rc<dyn BoxHub>,
    /// Tells a box project's host stub apart (its files live in its own box, not on this host). Only `locate` is used.
    pub registry: Option<Rc<dyn BoxRegistry>>,
    /// Forwards listening in a box project's own box; without it a box project's chat cannot forward.
    pub project_forwards: Option<Rc<dyn ProjectBoxForwardOpener>>,
    /// `(project_path)`: whether a box project's Browser tab runs its Chromium in the project box (`BoxBrowsers::runs_in_box`);
    /// else it runs on the host.
    pub browser_runs_in_box: Option<Rc<dyn Fn(&str) -> bool>>,
    /// Agent SSH: a chat's `orq-<name>` alias of its box, added to the summaries it reads (`ssh_alias`, `ssh_command`).
    pub ssh: Option<Rc<dyn TemporaryBoxSsh>>,
}
impl TemporaryBoxesConnection {
    /// The required ones; every other field is `None`.
    pub fn new(boxes: Rc<dyn TemporaryBoxes>, hub: Rc<dyn BoxHub>) -> Self {
        Self { boxes, hub, registry: None, project_forwards: None, browser_runs_in_box: None, ssh: None }
    }
}

/// Call options of the operations: who acts (forced by `with_principal`; `None`: the user), and the call's abort. The same type
/// as the `DaemonApi`'s, which passes it on.
pub use orq_contracts_1::mcp::daemon_api_contract::DaemonBoxCallOptions as BoxCallOptions;

// Box paths and shells

/// A path in the box: absolute as given, `~` / relative from the box user's home (`sys.os` and `sys.home` are read). `None` when
/// unusable.
pub fn box_path_for(sys: &BoxSysInfo, path: Option<&str>) -> Option<String> {
    todo!()
}

/// A path segment git reads as `.git`: any case (case-insensitive file systems), and as a Windows box resolves it (an NTFS stream
/// suffix and trailing dots or spaces dropped).
pub fn is_git_segment(segment: &str) -> bool {
    todo!()
}

rt::string_enum! {
    /// What [`GitMetadataFs::kind`] answers.
    pub enum GitEntryKind { File = "file", Dir = "dir", Symlink = "symlink", Other = "other" }
}

/// One entry of [`GitMetadataFs::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitMetadataEntry {
    pub name: String,
    pub dir: bool,
}

/// How the git-metadata rules read the file system the project's files live on (paths are host paths): this host's, or a box
/// project's over its link. Nothing here follows a symlink.
#[async_trait(?Send)]
pub trait GitMetadataFs {
    /// An entry's kind, the entry itself (a symlink is `symlink`; `None` when nothing readable is there).
    async fn kind(&self, path: &str) -> Result<Option<GitEntryKind>>;
    /// A directory's entries.
    async fn list(&self, dir: &str) -> Result<Vec<GitMetadataEntry>>;
    /// The first 256 bytes of a file (latin1), not through a symlink; `None` when they cannot be read.
    async fn head(&self, path: &str) -> Result<Option<String>>;
}

/// Whether a download target lies in git metadata: a `.git` segment in the path as asked or as resolved (realpath, inside
/// `project_root`), or a directory from its parent up to the project root that is a git directory (a bare repository, a
/// worktree's or submodule's gitdir) or one entry short of one, its parent judged with the target in it. `fs`: this host's when
/// `None`.
pub async fn inside_git_metadata(project_root: &str, requested: &str, resolved: &str, fs: Option<&dyn GitMetadataFs>) -> Result<bool> {
    todo!()
}

/// Whether an unpacked tree (`root` a real directory) holds a `.git` entry anywhere, or a directory that is a git directory or
/// one entry short of one, as a download's parent is judged (symlinks are not followed). `fs`: this host's when `None`.
pub async fn contains_git_metadata(root: &str, fs: Option<&dyn GitMetadataFs>) -> Result<bool> {
    todo!()
}

/// The default shell of a box: PowerShell on Windows, bash elsewhere.
pub fn default_shell(os: BoxOs) -> BoxShell {
    if os == BoxOs::Win32 { BoxShell::Powershell } else { BoxShell::Bash }
}

/// What [`shell_argv`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxShellArgv {
    pub command: String,
    pub args: Vec<String>,
}

/// The argv a command line runs with in `shell` on a box of `os`; `None` when the shell does not exist there.
pub fn shell_argv(shell: BoxShell, os: BoxOs, command: &str) -> Option<BoxShellArgv> {
    todo!()
}

// Jobs and forwards

/// The last `cap` bytes of a stream, and how many bytes it carried in all.
struct OutputTail {
    cap: usize,
    chunks: Vec<Bytes>,
    held: usize,
    total: i64,
}

/// A background job this daemon follows.
struct Job {
    job_id: String,
    box_id: String,
    tail: RefCell<OutputTail>,
    /// Output bytes received (the offset a re-follow resumes from).
    received: Cell<i64>,
    running: Cell<bool>,
    exit_code: Cell<Option<i64>>,
    signal: RefCell<Option<String>>,
    started_at: Option<String>,
    finished_at: RefCell<Option<String>>,
    lost: RefCell<Option<String>>,
    /// Whether the box's buffer was released after the exit was seen.
    released: Cell<bool>,
    /// Woken on every output chunk and on the exit.
    waiters: Emitter<()>,
    /// Undoes the current process's listeners and any reconnect subscription.
    detach: RefCell<Rc<dyn Fn()>>,
}

/// Download staging paths a project box could not remove.
struct LeftStaging {
    fs: BoxProjectFs,
    paths: RefCell<IndexSet<String>>,
    unsubscribe: Subscription,
}

/// A box's port → its forward, made or being made (`Promise::ptr_eq` is what TS's `===` compares). A later call may find its map
/// replaced, so calls hold the map they put a forward in.
type PortForwards<T> = Rc<RefCell<IndexMap<i64, Promise<Result<Rc<T>>>>>>;

/// The tools' backend. Used as `Rc<TemporaryBoxTools>`: what outlives a call (box changes, job events, cleanups) holds it.
pub struct TemporaryBoxTools {
    deps: TemporaryBoxToolsDeps,
    clock: Rc<dyn TemporaryBoxClock>,
    connection: RefCell<Option<Rc<TemporaryBoxesConnection>>>,
    /// The chat-close cleanup's view of the box service, independent of `connect`.
    cleanup_boxes: RefCell<Option<Rc<dyn TemporaryBoxes>>>,
    unsubscribe_boxes: RefCell<Option<Subscription>>,
    availability: Emitter<()>,
    jobs: RefCell<IndexMap<String, Rc<Job>>>,
    forwards: RefCell<IndexMap<String, PortForwards<dyn BoxHostForward>>>,
    /// Per temporary box and port: the listener in the calling chat's project box (box projects).
    project_forwards: RefCell<IndexMap<String, PortForwards<dyn ProjectBoxForward>>>,
    /// Box cleanups in flight (a destroy and its change event both ask for one).
    closing: RefCell<IndexMap<String, Promise<()>>>,
    /// Per project box: download staging paths it could not remove, retried when it reconnects or is used again, dropped when it
    /// is destroyed.
    left_staging: RefCell<IndexMap<String, Rc<LeftStaging>>>,
}
impl TemporaryBoxTools {
    /// `new TemporaryBoxTools(deps)`.
    pub fn new(deps: TemporaryBoxToolsDeps) -> Rc<Self> {
        Rc::new(Self {
            clock: deps.clock.clone().unwrap_or_else(|| Rc::new(SystemClock)),
            deps,
            connection: RefCell::default(),
            cleanup_boxes: RefCell::default(),
            unsubscribe_boxes: RefCell::default(),
            availability: Emitter::new(),
            jobs: RefCell::default(),
            forwards: RefCell::default(),
            project_forwards: RefCell::default(),
            closing: RefCell::default(),
            left_staging: RefCell::default(),
        })
    }

    // Wiring

    /// Attach the box service (it calls this once its records are loaded). From then on the box tools are advertised to chats and
    /// every operation reaches it. `off()` disconnects, unless another connection replaced this one.
    pub fn connect(self: &Rc<Self>, connection: TemporaryBoxesConnection) -> Subscription {
        todo!()
    }

    /// The box service for the chat-close cleanup only ([`TemporaryBoxTools::chat_closed`]), set once at startup and kept whatever
    /// the plugin switch says: a box rented before the plugin was turned off still bills, so its chat closing still destroys it.
    /// Nothing else reaches the boxes through it: only `list` and `destroy_box` are used.
    pub fn set_cleanup(&self, boxes: Rc<dyn TemporaryBoxes>) {
        self.cleanup_boxes.replace(Some(boxes));
    }

    /// Whether boxes can be rented now (the box tools are advertised only then).
    pub fn available(&self) -> bool {
        self.connection.borrow().is_some()
    }

    /// Called whenever [`TemporaryBoxTools::available`] may have changed (the daemon re-sends chat tool manifests).
    pub fn on_availability_change(&self, listener: impl Fn() + 'static) -> Subscription {
        self.availability.on(move |()| listener())
    }

    /// Daemon stop: close the host-side forwards; detached jobs keep running in their boxes.
    pub async fn shutdown(self: &Rc<Self>) {
        todo!()
    }

    /// A chat closed (spec §13.3): destroy every temporary box it created and has not destroyed yet, with reason `chat-closed`.
    /// Never fails; failures are logged (the box shows `destroy-failed`).
    pub fn chat_closed(self: &Rc<Self>, thread_id: &str) {
        todo!()
    }

    // Records (the routes)

    /// An agent: its chat's temporary boxes; a person: every temporary box, or one chat's.
    pub fn list(&self, principal: &CallerPrincipal, thread_id: Option<&str>) -> BoxOutcome<Vec<BoxSummary>> {
        todo!()
    }

    /// One temporary box this principal may reach.
    pub fn get(&self, principal: &CallerPrincipal, box_id: &str) -> BoxOutcome<BoxSummary> {
        todo!()
    }

    /// An APPROVED `create_box` (agent principals only): the record is created and provisioning starts. `body`: the request's, as
    /// sent (checked here).
    pub async fn create(self: &Rc<Self>, principal: &CallerPrincipal, body: &Value) -> BoxOutcome<BoxSummary> {
        todo!()
    }

    /// Destroy an owned box and wait for the provider to confirm. Idempotent. TS's default `reason`: `agent`.
    pub async fn destroy(self: &Rc<Self>, principal: &CallerPrincipal, box_id: &str, reason: TemporaryBoxDestroyReason) -> BoxOutcome<BoxSummary> {
        todo!()
    }

    // Operations (DaemonApi)

    /// Wait until an owned box is `ready` (event-driven: box changes), it fails, `timeout_ms` passes, or the call is aborted.
    pub async fn wait_ready(self: &Rc<Self>, box_id: &str, timeout_ms: i64, options: BoxCallOptions) -> BoxOutcome<BoxSummary> {
        todo!()
    }

    /// Run a command in an owned, ready box: in the foreground (output tails returned) or as a background job.
    pub async fn exec(self: &Rc<Self>, box_id: &str, request: BoxExecRequest, options: BoxCallOptions) -> BoxOutcome<BoxExecResult> {
        todo!()
    }

    /// A background job's state and output tail. `wait_ms` > 0 waits (event-driven) until it exits, the wait ends or the call is
    /// aborted. A job this daemon does not follow (it restarted) is followed again from the box's buffer.
    pub async fn job_output(self: &Rc<Self>, box_id: &str, job_id: &str, wait_ms: i64, options: BoxCallOptions) -> BoxOutcome<BoxJobOutput> {
        todo!()
    }

    /// Copy a file or directory from the calling chat's project into an owned box.
    pub async fn upload(self: &Rc<Self>, box_id: &str, request: BoxTransferRequest, options: BoxCallOptions) -> Result<BoxOutcome<BoxTransferResult>> {
        todo!()
    }

    /// Copy a file or directory from an owned box into the calling chat's project. `local_path` is the new item's path: an
    /// existing file is replaced, an existing directory is refused. Written to a temporary sibling first and renamed into place,
    /// so a failed download leaves nothing half done.
    pub async fn download(self: &Rc<Self>, box_id: &str, request: BoxTransferRequest, options: BoxCallOptions) -> Result<BoxOutcome<BoxTransferResult>> {
        todo!()
    }

    /// `show_image` in a box chat (design 2026-11-10 §9.3): one regular file of the calling chat's OWN project box (never a
    /// temporary box or another project's) as the agent there names it (absolute, or from the box user's home), symlinks followed
    /// inside the box, read whole up to `max_bytes`. Nothing is written anywhere; what the bytes are is the caller's to check.
    pub async fn read_chat_file(&self, remote_path: &str, max_bytes: i64, options: BoxCallOptions) -> Result<BoxOutcome<BoxChatFile>> {
        todo!()
    }

    /// Expose an owned box's port where the calling chat can reach it (reused for the same port; closed when the box goes): on a
    /// host loopback port, or, for a box project's chat, on its project box's loopback, plus a host loopback port while its
    /// Browser tab runs on the host. Refused rather than answered with a URL the chat could not open.
    pub async fn forward_port(self: &Rc<Self>, box_id: &str, port: i64, options: BoxCallOptions) -> Result<BoxOutcome<BoxForwardResult>> {
        todo!()
    }
}
