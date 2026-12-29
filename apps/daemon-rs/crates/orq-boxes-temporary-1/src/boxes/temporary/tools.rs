//! Port of apps/daemon/src/boxes/temporary/tools.ts
//!
//! Temporary boxes for agent chats, the daemon side of the box MCP tools: the ownership rule, and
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
use super::contract::{BoxBackgroundResult, BoxForegroundResult, BoxTransferKind, CreateTemporaryBoxInput, TemporaryBoxSshAlias};
use super::contract::{
    BoxChatFile, BoxExecRequest, BoxExecResult, BoxForwardResult, BoxJobOutput, BoxOutputTail, BoxShell, BoxTransferRequest, BoxTransferResult,
    TemporaryBoxSsh, TemporaryBoxes,
};
use super::project_forwards::{ProjectBoxForward, ProjectBoxForwardError, ProjectBoxForwardErrorCode, ProjectBoxForwardOpener, ProjectBoxUpstream};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::box_tools::{
    CreateTemporaryBoxRequest, TEMPORARY_BOX_MAX_LIFETIME_MINUTES, TEMPORARY_BOX_MIN_LIFETIME_MINUTES, TEMPORARY_BOX_PURPOSE_MAX_CHARS,
};
use orq_api_5::api_pkg::{
    BoxDestroyedReason, BoxDetachSpec, BoxFsDirEntry, BoxFsKind, BoxFsStat, BoxFsStatParams, BoxKind, BoxOs, BoxPathMap, BoxPathParams,
    BoxProcReleaseParams, BoxProviderId, BoxPurpose, BoxSetupStepState, BoxState, BoxSummary, BoxSysInfo, CallerPrincipal, TemporaryBoxDestroyReason,
    box_methods,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxExit, BoxHostForward, BoxHub, BoxProcess, BoxProcessExt, BoxReadFileOptions, BoxRegistry,
    BoxRequestOptions, BoxWriteFileOptions,
};
use orq_boxes_remote_1::boxes::remote::fs::errors::BoxFsUnavailableError;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{
    BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsLocation, ProjectFsMkdirOptions, ProjectFsReadOptions, ProjectFsRmOptions,
    ProjectFsStatOptions, ProjectFsWriteOptions, locate_project_fs,
};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use orq_contracts_1::mcp::daemon_api_contract::DaemonRefusal;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, ReadStreamOptions, RmOptions, WriteStreamOptions};
use rt::process::{ChildProcess, SIGKILL, SIGTERM, SpawnOptions, Stdio};
use rt::promise::{Deferred, finish_all, finish4};
use rt::stream::{Bytes, PassThrough, Readable, Transform, TransformOptions, pipeline};
use rt::time::Timer;
use rt::{Error, Promise, Result, buffer, fs, path, str16};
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

fn refusal(status: u16, code: &str, message: impl Into<String>) -> BoxRefusal {
    BoxRefusal { code: code.to_owned(), message: message.into(), status }
}
fn refuse<T, E: From<BoxRefusal>>(status: u16, code: &str, message: impl Into<String>) -> std::result::Result<T, E> {
    Err(refusal(status, code, message).into())
}

/// How a step of an operation stops it: a refusal is its answer (TS `return refuse(…)`), an error goes to the nearest handler (TS
/// `throw`).
enum Stop {
    Refused(BoxRefusal),
    Threw(Error),
}
impl From<BoxRefusal> for Stop {
    fn from(refusal: BoxRefusal) -> Self {
        Stop::Refused(refusal)
    }
}
impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Stop::Threw(error)
    }
}
type Step<T> = std::result::Result<T, Stop>;

/// An operation nobody handles the errors of: they are its caller's.
fn unhandled<T>(step: Step<T>) -> Result<BoxOutcome<T>> {
    match step {
        Ok(value) => Ok(Ok(value)),
        Err(Stop::Refused(refusal)) => Ok(Err(refusal)),
        Err(Stop::Threw(error)) => Err(error),
    }
}
/// TS `catch (error) { return handler(error) }`.
fn caught<T>(step: Step<T>, handler: impl FnOnce(Error) -> BoxRefusal) -> BoxOutcome<T> {
    step.map_err(|stop| match stop {
        Stop::Refused(refusal) => refusal,
        Stop::Threw(error) => handler(error),
    })
}

/// The HTTP status of a `BoxErrorCode`; `None` for any other code.
fn box_error_status(code: &str) -> Option<u16> {
    Some(match code {
        "BOXES_DISABLED" => 503,
        "BOX_NOT_FOUND" => 404,
        "BOX_IS_PROJECT" => 409,
        "BOX_NOT_READY" => 409,
        "BOX_PROVIDER_NOT_CONFIGURED" => 409,
        "BOX_PROVIDER_ERROR" => 502,
        "BOX_INVALID_REQUEST" => 400,
        "BOX_CONNECTION_NOT_CONFIGURED" => 409,
        "BOX_UNSUPPORTED" => 400,
        "BOX_TAILSCALE_NEEDS_PERMISSION" => 409,
        "BOX_CONFIG_CHANGE_NOT_FOUND" => 404,
        "BOX_CONFIG_CHANGE_DECIDED" => 409,
        "BOX_DESTROYED" => 410,
        "BOX_IN_USE" => 409,
        _ => return None,
    })
}

fn disabled() -> BoxRefusal {
    refusal(503, "BOXES_DISABLED", "Temporary boxes are not available: the Ephemeral AI VMs plugin is off or still starting.")
}
fn not_found() -> BoxRefusal {
    refusal(404, "BOX_NOT_FOUND", "No temporary box of this chat has that id (list_boxes shows this chat's boxes).")
}
fn cancelled(message: &str) -> BoxRefusal {
    refusal(499, "CANCELLED", message)
}

/// The longest service or box message passed on to the agent.
const MAX_MESSAGE_CHARS: usize = 600;

fn clip(text: &str, max: usize) -> String {
    if str16::len(text) <= max { text.to_owned() } else { format!("{}…", str16::slice(text, 0, max as i64 - 1)) }
}

/// An error's name and code only, for logs: messages can quote paths or provider text.
fn error_name(error: &Error) -> String {
    error.code().map_or_else(|| error.name().to_owned(), |code| format!("{} {code}", error.name()))
}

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
pub use orq_contracts_1::mcp::daemon_api_contract::DaemonOperationOptions as BoxCallOptions;

// Output tails

/// The last `cap` bytes of a stream, and how many bytes it carried in all.
struct OutputTail {
    cap: usize,
    chunks: Vec<Bytes>,
    held: usize,
    total: i64,
}
impl OutputTail {
    fn new(cap: usize) -> Self {
        Self { cap, chunks: Vec::new(), held: 0, total: 0 }
    }
    fn push(&mut self, chunk: &Bytes) {
        if chunk.is_empty() {
            return;
        }
        // The box names the offset a job is followed from.
        self.total = self.total.saturating_add(chunk.len() as i64);
        self.chunks.push(chunk.clone());
        self.held += chunk.len();
        // Compact once the held bytes reach twice the cap: amortised, and never more than 2 × cap in memory.
        if self.held >= self.cap * 2 {
            let mut tail = self.chunks.concat();
            tail.drain(..tail.len().saturating_sub(self.cap));
            self.held = tail.len();
            self.chunks = vec![tail.into()];
        }
    }
    fn snapshot(&self) -> BoxOutputTail {
        let held = self.chunks.concat();
        let mut bytes = &held[held.len().saturating_sub(self.cap)..];
        let truncated = self.total > bytes.len() as i64;
        // A cut tail may start inside a UTF-8 character: drop its continuation bytes.
        if truncated {
            let start = bytes.iter().take(3).take_while(|byte| **byte & 0xc0 == 0x80).count();
            bytes = &bytes[start..];
        }
        BoxOutputTail { text: buffer::to_utf8(bytes), bytes: self.total, truncated }
    }
}

// Box paths and shells

/// A path in the box: absolute as given, `~` / relative from the box user's home (`sys.os` and `sys.home` are read). `None` when
/// unusable.
pub fn box_path_for(sys: &BoxSysInfo, path: Option<&str>) -> Option<String> {
    let Some(path) = path.filter(|path| !path.is_empty()) else { return Some(sys.home.clone()) };
    if path.contains('\0') {
        return None;
    }
    if sys.os == BoxOs::Win32 {
        if rt::re!(r"^(?:[A-Za-z]:[\\/]|\\\\)").test(path) {
            return Some(path.to_owned());
        }
        let rest = if path == "~" { "" } else { path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")).unwrap_or(path) };
        let home = sys.home.trim_end_matches(['\\', '/']);
        return Some(if rest.is_empty() { sys.home.clone() } else { format!("{home}\\{}", rest.replace('/', "\\")) });
    }
    if path.starts_with('/') {
        return Some(path.to_owned());
    }
    let rest = if path == "~" { "" } else { path.strip_prefix("~/").unwrap_or(path) };
    Some(if rest.is_empty() { sys.home.clone() } else { format!("{}/{rest}", sys.home.trim_end_matches('/')) })
}

/// The last segment of a box path (either separator).
fn box_basename(path: &str) -> &str {
    path.split(['\\', '/']).rfind(|segment| !segment.is_empty()).unwrap_or("")
}

const GIT_METADATA_REFUSAL: &str = "local_path is inside git metadata (a .git directory or a git directory) or would start or complete a git directory (a HEAD, commondir, objects or refs): box_download never writes there. Choose a path in the project's working files.";
const GIT_TREE_REFUSAL: &str = "The directory holds git metadata (a .git entry, a git directory, or part of one: a HEAD git reads, a commondir, objects with refs): box_download never copies that. Send a git bundle or a patch instead, or download the files without .git.";
const NOT_A_DIRECTORY_REFUSAL: &str = "remote_path is a symbolic link to a directory, not the directory itself: name the directory it points to.";

/// A file name as a Windows box resolves it: an NTFS stream suffix (`::$INDEX_ALLOCATION`) and trailing dots or spaces dropped,
/// lower-cased.
fn plain_name(name: &str) -> String {
    name.split(':').next().unwrap_or(name).trim_end_matches(['.', ' ']).to_lowercase()
}

/// A path segment git reads as `.git`: any case (case-insensitive file systems), and as a Windows box resolves it (an NTFS stream
/// suffix and trailing dots or spaces dropped).
pub fn is_git_segment(segment: &str) -> bool {
    plain_name(segment) == ".git"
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

/// How much of a file named HEAD is read to tell one git reads apart (git reads at most 256 bytes of it).
const GIT_HEAD_PROBE_BYTES: usize = 256;

/// The git-metadata rules' view of this host.
struct HostGitMetadataFs;
#[async_trait(?Send)]
impl GitMetadataFs for HostGitMetadataFs {
    async fn kind(&self, path: &str) -> Result<Option<GitEntryKind>> {
        let Ok(stats) = fs::lstat(path).await else { return Ok(None) };
        Ok(Some(if stats.is_directory() {
            GitEntryKind::Dir
        } else if stats.is_file() {
            GitEntryKind::File
        } else if stats.is_symbolic_link() {
            GitEntryKind::Symlink
        } else {
            GitEntryKind::Other
        }))
    }
    async fn list(&self, dir: &str) -> Result<Vec<GitMetadataEntry>> {
        Ok(fs::readdir_types(dir).await?.into_iter().map(|entry| GitMetadataEntry { dir: entry.is_directory(), name: entry.name }).collect())
    }
    async fn head(&self, path: &str) -> Result<Option<String>> {
        let Ok(file) = fs::open(path, fs::constants::O_RDONLY | fs::constants::O_NOFOLLOW).await else { return Ok(None) };
        let mut buffer = [0; GIT_HEAD_PROBE_BYTES];
        let head = file.read(&mut buffer, Some(0)).await.ok().map(|read| buffer::to_latin1(&buffer[..read]));
        file.close().await?;
        Ok(head)
    }
}

/// The git-metadata rules' view of a box project (one `fs.stat` / `fs.readdir` per question, never through a symlink).
struct BoxGitMetadataFs(BoxProjectFs);
#[async_trait(?Send)]
impl GitMetadataFs for BoxGitMetadataFs {
    async fn kind(&self, path: &str) -> Result<Option<GitEntryKind>> {
        match self.0.stat(path, ProjectFsStatOptions::LSTAT).await {
            Ok(stats) => Ok(stats.map(|stats| match stats.kind {
                BoxFsKind::Dir => GitEntryKind::Dir,
                BoxFsKind::File => GitEntryKind::File,
                BoxFsKind::Symlink => GitEntryKind::Symlink,
                BoxFsKind::Other => GitEntryKind::Other,
            })),
            // An unreadable entry reads as absent, like the host's lstat; a dropped link fails the transfer.
            Err(error) if error.is::<BoxFsUnavailableError>() => Err(error),
            Err(_) => Ok(None),
        }
    }
    async fn list(&self, dir: &str) -> Result<Vec<GitMetadataEntry>> {
        let windows = matches!(self.0.connection.paths(), BoxPathMap::WindowsPrefix { .. });
        // The box's own answer, unfiltered: an entry skipped here could hide a `.git` below it.
        let entries = self.0.connection.request(box_methods::FsReaddir, BoxPathParams { path: self.0.to_box(dir)? }, Default::default()).await?;
        let read = |entry: BoxFsDirEntry| {
            let name = entry.name;
            if matches!(name.as_str(), "" | "." | "..") || name.contains(['/', '\0']) || (windows && name.contains('\\')) {
                return Err(Error::new("The project's box listed an entry that is not a file name."));
            }
            Ok(GitMetadataEntry { name, dir: entry.kind == BoxFsKind::Dir })
        };
        entries.into_iter().map(read).collect()
    }
    async fn head(&self, path: &str) -> Result<Option<String>> {
        match self.0.read(path, ProjectFsBoundedReadOptions::new(GIT_HEAD_PROBE_BYTES as i64)).await {
            Ok(bytes) => Ok(Some(buffer::to_latin1(&bytes))),
            Err(error) if error.is::<BoxFsUnavailableError>() => Err(error),
            Err(_) => Ok(None),
        }
    }
}

rt::string_enum! {
    /// The entries git's discovery reads in a directory to take it for a git directory (`is_git_directory`).
    enum GitDirEntry { Head = "HEAD", Objects = "objects", Refs = "refs", Commondir = "commondir" }
}

/// The git-directory entry a file name would be, spelled as [`plain_name`] reads it.
fn git_dir_entry(name: &str) -> Option<GitDirEntry> {
    let plain = plain_name(name);
    GitDirEntry::ALL.iter().copied().find(|entry| entry.as_str().to_lowercase() == plain)
}

/// Whether `dir` is a git directory or one entry short of one, so that no download completes one piece by piece. Git's discovery
/// takes a directory for a git directory when it holds a HEAD it reads as one and either `objects` and `refs`, or a `commondir`
/// naming a directory that has them (whose config and hooks then apply). Refused, then: `objects` with `refs`, a HEAD with any of
/// the others, any `commondir`, and a lone HEAD git reads as one (a symbolic ref or an object id; a symlink or an unreadable file
/// counts as one). A lone file named HEAD holding anything else (notes, a fixture) is an ordinary file: git rejects that
/// directory, and a download can neither replace it nor add a piece beside it, as `adding` (the entry a download is about to
/// create in `dir`, matched by [`git_dir_entry`]) counts as present (a HEAD as one git reads). Git follows symlinks there
/// (`objects -> o` still makes one), so a symlink of one of those names counts as present wherever it points; nothing is followed
/// here.
async fn looks_like_git_dir(dir: &str, fs: &dyn GitMetadataFs, adding: Option<GitDirEntry>) -> Result<bool> {
    let kind_of = async |entry: GitDirEntry| if adding == Some(entry) { Ok(None) } else { fs.kind(&path::join(&[dir, entry.as_str()])).await };
    let (head_kind, objects_kind, refs_kind, commondir_kind) =
        finish4(kind_of(GitDirEntry::Head), kind_of(GitDirEntry::Objects), kind_of(GitDirEntry::Refs), kind_of(GitDirEntry::Commondir)).await?;
    let present = |entry: GitDirEntry, kind: Option<GitEntryKind>, wanted: GitEntryKind| {
        adding == Some(entry) || kind == Some(wanted) || kind == Some(GitEntryKind::Symlink)
    };
    let head = present(GitDirEntry::Head, head_kind, GitEntryKind::File);
    let objects = present(GitDirEntry::Objects, objects_kind, GitEntryKind::Dir);
    let refs = present(GitDirEntry::Refs, refs_kind, GitEntryKind::Dir);
    if present(GitDirEntry::Commondir, commondir_kind, GitEntryKind::File) || (objects && refs) {
        return Ok(true);
    }
    if !head {
        return Ok(false);
    }
    if objects || refs || adding == Some(GitDirEntry::Head) || head_kind == Some(GitEntryKind::Symlink) {
        return Ok(true);
    }
    // A HEAD git reads as one (`validate_headref`): a symbolic ref into `refs/`, or an object id.
    let start = fs.head(&path::join(&[dir, "HEAD"])).await?;
    Ok(start.is_none_or(|start| rt::re!(r"^(?:ref:\s*refs\/|[0-9a-fA-F]{40})").test(&start)))
}

/// Whether a download target lies in git metadata: a `.git` segment in the path as asked or as resolved (realpath, inside
/// `project_root`), or a directory from its parent up to the project root that is a git directory (a bare repository, a
/// worktree's or submodule's gitdir) or one entry short of one, its parent judged with the target in it. `fs`: this host's when
/// `None`.
pub async fn inside_git_metadata(project_root: &str, requested: &str, resolved: &str, fs: Option<&dyn GitMetadataFs>) -> Result<bool> {
    let fs = fs.unwrap_or(&HostGitMetadataFs);
    if requested.split(['\\', '/']).any(is_git_segment) {
        return Ok(true);
    }
    if path::relative(project_root, resolved).split('/').any(is_git_segment) {
        return Ok(true);
    }
    let mut adding = git_dir_entry(&path::basename(resolved)).or_else(|| git_dir_entry(box_basename(requested)));
    let mut dir = path::dirname(resolved);
    loop {
        if looks_like_git_dir(&dir, fs, adding.take()).await? {
            return Ok(true);
        }
        let parent = path::dirname(&dir);
        if dir == project_root || parent == dir || !path::is_inside(project_root, &dir) {
            return Ok(false);
        }
        dir = parent;
    }
}

/// Directories of one tree level checked at once (a box project answers each over its link).
const GIT_SCAN_PARALLEL: usize = 16;

/// Whether an unpacked tree (`root` a real directory) holds a `.git` entry anywhere, or a directory that is a git directory or
/// one entry short of one, as a download's parent is judged (symlinks are not followed). `fs`: this host's when `None`.
pub async fn contains_git_metadata(root: &str, fs: Option<&dyn GitMetadataFs>) -> Result<bool> {
    let fs = fs.unwrap_or(&HostGitMetadataFs);
    let mut level = vec![root.to_owned()];
    while !level.is_empty() {
        let next: RefCell<Vec<String>> = RefCell::default();
        let scan = async |dir: &String| -> Result<bool> {
            if looks_like_git_dir(dir, fs, None).await? {
                return Ok(true);
            }
            for entry in fs.list(dir).await? {
                if is_git_segment(&entry.name) {
                    return Ok(true);
                }
                if entry.dir {
                    next.borrow_mut().push(path::join(&[dir.as_str(), &entry.name]));
                }
            }
            Ok(false)
        };
        for dirs in level.chunks(GIT_SCAN_PARALLEL) {
            if finish_all(dirs.iter().map(&scan)).await?.contains(&true) {
                return Ok(true);
            }
        }
        level = next.take();
    }
    Ok(false)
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
    let argv =
        |command: &str, args: &[&str]| Some(BoxShellArgv { command: command.to_owned(), args: args.iter().map(|&arg| arg.to_owned()).collect() });
    match shell {
        // A login shell: the box user's profile (PATH additions of installed toolchains) applies.
        BoxShell::Bash => argv("bash", &["-lc", command]),
        BoxShell::Sh => argv("sh", &["-c", command]),
        BoxShell::Powershell => argv(
            if os == BoxOs::Win32 { "powershell.exe" } else { "pwsh" },
            &[
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                // UTF-8 out, whatever the console code page.
                &format!("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; {command}"),
            ],
        ),
        BoxShell::Cmd if os == BoxOs::Win32 => argv("cmd.exe", &["/d", "/s", "/c", command]),
        BoxShell::Cmd => None,
    }
}

// Jobs and forwards

/// Why a job ended here when the box tools closed.
const JOB_UNFOLLOWED: &str =
    "The daemon stopped following the job (the box tools were turned off, or the daemon is stopping); it may still be running in its box.";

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
    /// Woken on every output chunk and on the exit.
    waiters: Emitter<()>,
    /// Undoes the current process's listeners and any reconnect subscription.
    detach: RefCell<Rc<dyn Fn()>>,
}
impl Job {
    fn new(job_id: String, box_id: &str, started_at: Option<String>) -> Self {
        Self {
            job_id,
            box_id: box_id.to_owned(),
            tail: RefCell::new(OutputTail::new(JOB_OUTPUT_TAIL_BYTES)),
            received: Cell::new(0),
            running: Cell::new(true),
            exit_code: Cell::new(None),
            signal: RefCell::default(),
            started_at,
            finished_at: RefCell::default(),
            lost: RefCell::default(),
            waiters: Emitter::new(),
            detach: RefCell::new(Rc::new(|| {})),
        }
    }
    fn wake(&self) {
        self.waiters.emit(&());
    }
    fn detach(&self) {
        let detach = self.detach.borrow().clone();
        detach();
    }
    /// It ended without an exit seen here.
    fn lose(&self, why: String) {
        self.running.set(false);
        self.lost.replace(Some(why));
    }
    fn is_followed(&self) -> bool {
        self.running.get() && self.lost.borrow().is_none()
    }
    fn snapshot(&self) -> BoxJobOutput {
        BoxJobOutput {
            job_id: self.job_id.clone(),
            running: self.running.get(),
            exit_code: self.exit_code.get(),
            signal: self.signal.borrow().clone(),
            output: self.tail.borrow().snapshot(),
            started_at: self.started_at.clone(),
            finished_at: self.finished_at.borrow().clone(),
            lost: self.lost.borrow().clone(),
        }
    }
}

/// The calling chat's project, for file transfers: its root (a host path) and, for a box project, the file system of its box.
struct ChatProject {
    root: String,
    fs: Option<BoxProjectFs>,
}

/// What a wait for a box's readiness has to undo once it is answered.
#[derive(Default)]
struct ReadyWait {
    answer: Deferred<BoxOutcome<BoxSummary>>,
    unsubscribe: RefCell<Option<Subscription>>,
    timer: RefCell<Option<TemporaryBoxTimer>>,
    aborts: Cell<Option<u64>>,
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
/// A failed forward is not remembered, even when nobody awaits it any more. Who awaits one may see it fail first: it calls
/// [`forget_forward`] itself, so its answer finds the port free, as in TS.
fn forget_failed<T: ?Sized + 'static>(ports: &PortForwards<T>, port: i64, forward: &Promise<Result<Rc<T>>>) {
    let (ports, forward) = (ports.clone(), forward.clone());
    rt::spawn(async move {
        if forward.clone().await.is_err() {
            forget_forward(&ports, port, &forward);
        }
    })
    .detach();
}
fn forget_forward<T: ?Sized>(ports: &PortForwards<T>, port: i64, forward: &Promise<Result<Rc<T>>>) {
    let mut ports = ports.borrow_mut();
    if ports.get(&port).is_some_and(|held| held.ptr_eq(forward)) {
        ports.shift_remove(&port);
    }
}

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
    /// The job recoveries under way, by `<boxId>|<jobId>`.
    recoveries: RefCell<IndexMap<String, Promise<BoxOutcome<Rc<Job>>>>>,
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
            recoveries: RefCell::default(),
            left_staging: RefCell::default(),
        })
    }

    // Wiring

    /// Attach the box service (it calls this once its records are loaded). From then on the box tools are advertised to chats and
    /// every operation reaches it. `off()` disconnects, unless another connection replaced this one.
    pub fn connect(self: &Rc<Self>, connection: TemporaryBoxesConnection) -> Subscription {
        self.unsubscribe_from_boxes();
        let connection = Rc::new(connection);
        self.connection.replace(Some(connection.clone()));
        let tools = self.clone();
        let subscription = connection.boxes.on_change(Rc::new(move |box_id| tools.box_changed(box_id)));
        self.unsubscribe_boxes.replace(Some(subscription));
        self.availability.emit(&());
        let tools = self.clone();
        Subscription::new(move || {
            if !tools.linked().is_some_and(|current| Rc::ptr_eq(&current, &connection)) {
                return;
            }
            tools.unsubscribe_from_boxes();
            tools.connection.take();
            rt::spawn(tools.clone().close_everything()).detach();
            tools.availability.emit(&());
        })
    }

    fn unsubscribe_from_boxes(&self) {
        let subscription = self.unsubscribe_boxes.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
    }

    /// What the box service handed over, while it is connected.
    fn linked(&self) -> Option<Rc<TemporaryBoxesConnection>> {
        self.connection.borrow().clone()
    }

    fn is_chat_open(&self, thread_id: &str) -> bool {
        self.deps.is_chat_open.as_ref().is_none_or(|is_open| is_open(thread_id))
    }

    fn new_id(&self) -> String {
        self.deps.new_id.as_ref().map_or_else(rt::crypto::random_uuid, |new_id| new_id())
    }

    fn warn(&self, message: &str, error: &Error) {
        if let Some(logger) = &self.deps.logger {
            logger.warn(&format!("{message} {}", error_name(error)));
        }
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
        self.unsubscribe_from_boxes();
        self.clone().close_everything().await;
    }

    /// A chat closed: destroy every temporary box it created and has not destroyed yet, with reason `chat-closed`.
    /// Never fails; failures are logged (the box shows `destroy-failed`).
    pub fn chat_closed(self: &Rc<Self>, thread_id: &str) {
        // Not only while connected: with the plugin off the boxes keep billing, so a closed chat's still go.
        let boxes = self.linked().map(|connection| connection.boxes.clone()).or_else(|| self.cleanup_boxes.borrow().clone());
        let Some(boxes) = boxes else { return };
        for summary in boxes.list() {
            if summary.purpose != BoxPurpose::Temporary || summary.thread_id.as_deref() != Some(thread_id) {
                continue;
            }
            if matches!(summary.state, BoxState::Destroyed | BoxState::Destroying) {
                continue;
            }
            self.destroy_quietly(&boxes, &summary.id, BoxDestroyedReason::ChatClosed);
        }
    }

    // Records (the routes)

    /// An agent: its chat's temporary boxes; a person: every temporary box, or one chat's.
    pub fn list(&self, principal: &CallerPrincipal, thread_id: Option<&str>) -> BoxOutcome<Vec<BoxSummary>> {
        let connection = self.linked().ok_or_else(disabled)?;
        let owner = match principal {
            CallerPrincipal::External { .. } => return refuse(403, "PERMISSION_DENIED", "The box tools are for agent chats only."),
            CallerPrincipal::Agent(agent) => Some(agent.thread_id.as_str()),
            CallerPrincipal::User => thread_id,
        };
        let theirs =
            |summary: &BoxSummary| summary.purpose == BoxPurpose::Temporary && owner.is_none_or(|owner| summary.thread_id.as_deref() == Some(owner));
        Ok(connection.boxes.list().into_iter().filter(theirs).map(|summary| self.with_known_ssh(principal, summary)).collect())
    }

    /// One temporary box this principal may reach.
    pub fn get(&self, principal: &CallerPrincipal, box_id: &str) -> BoxOutcome<BoxSummary> {
        Ok(self.with_known_ssh(principal, self.owned(principal, box_id)?))
    }

    /// An agent's view of its box: its SSH alias and command, when it has one.
    fn with_known_ssh(&self, principal: &CallerPrincipal, summary: BoxSummary) -> BoxSummary {
        let CallerPrincipal::Agent(agent) = principal else { return summary };
        let ssh = self.linked().and_then(|connection| connection.ssh.clone());
        let alias = ssh.and_then(|ssh| ssh.alias_for(&agent.thread_id, &summary.id));
        with_ssh(summary, alias)
    }

    /// An APPROVED `create_box` (agent principals only): the record is created and provisioning starts. `body`: the request's, as
    /// sent (checked here).
    pub async fn create(self: &Rc<Self>, principal: &CallerPrincipal, body: &Value) -> BoxOutcome<BoxSummary> {
        let boxes = self.linked().ok_or_else(disabled)?.boxes.clone();
        let CallerPrincipal::Agent(agent) = principal else {
            return refuse(403, "PERMISSION_DENIED", "Temporary boxes are created only by an agent chat's create_box, after the owner approved it.");
        };
        let thread_id = &agent.thread_id;
        if !self.is_chat_open(thread_id) {
            return refuse(404, "THREAD_NOT_FOUND", "This chat is no longer open.");
        }
        let request = parse_create_request(body).map_err(|why| refusal(400, "BOX_INVALID_REQUEST", why))?;
        let input = CreateTemporaryBoxInput {
            thread_id: thread_id.clone(),
            kind: request.kind,
            provider: Some(request.provider),
            size: Some(request.size),
            region: Some(request.region),
            image: request.image,
            lifetime_minutes: request.lifetime_minutes,
            purpose_note: request.purpose_note,
        };
        let created = boxes.create_temporary_box(input).await.map_err(|error| self.service_refusal(&error, "The box could not be created."))?;
        // The chat closed while the box was being created: it never gets used, so it goes now.
        if !self.is_chat_open(thread_id) {
            self.destroy_quietly(&boxes, &created.id, BoxDestroyedReason::ChatClosed);
            return refuse(404, "THREAD_NOT_FOUND", "This chat closed while its box was being created; the box is being destroyed.");
        }
        Ok(created)
    }

    /// Destroy an owned box and wait for the provider to confirm. Idempotent. TS's default `reason`: `agent`.
    pub async fn destroy(self: &Rc<Self>, principal: &CallerPrincipal, box_id: &str, reason: TemporaryBoxDestroyReason) -> BoxOutcome<BoxSummary> {
        let found = self.owned(principal, box_id)?;
        let boxes = self.linked().ok_or_else(disabled)?.boxes.clone();
        if found.state != BoxState::Destroyed {
            boxes.destroy_box(box_id, reason.into()).await.map_err(|error| {
                self.service_refusal(&error, "The provider did not confirm the destroy; the box may still be billing. Try destroy_box again.")
            })?;
        }
        self.box_gone(box_id).await;
        Ok(boxes.get(box_id).unwrap_or(found))
    }

    // Operations (DaemonApi)

    /// Wait until an owned box is `ready` (event-driven: box changes), it fails, `timeout_ms` passes, or the call is aborted.
    pub async fn wait_ready(self: &Rc<Self>, box_id: &str, timeout_ms: i64, options: BoxCallOptions) -> BoxOutcome<BoxSummary> {
        let principal = options.principal.unwrap_or_default();
        self.owned(&principal, box_id)?;
        let boxes = self.linked().ok_or_else(disabled)?.boxes.clone();
        let wait = Rc::new(ReadyWait::default());
        let release = {
            let (tools, wait) = (self.clone(), wait.clone());
            move || {
                let (subscription, timer) = (wait.unsubscribe.take(), wait.timer.take());
                if let Some(subscription) = subscription {
                    subscription.off();
                }
                if let Some(timer) = timer {
                    tools.clock.clear_timer(&timer);
                }
            }
        };
        let finish: Rc<dyn Fn(BoxOutcome<BoxSummary>)> = {
            let (wait, release, signal) = (wait.clone(), release.clone(), options.signal.clone());
            Rc::new(move |outcome| {
                if wait.answer.is_settled() {
                    return;
                }
                release();
                if let (Some(signal), Some(id)) = (&signal, wait.aborts.take()) {
                    signal.off(id);
                }
                wait.answer.resolve(outcome);
            })
        };
        let check: Rc<dyn Fn()> = {
            let (tools, boxes, finish, box_id) = (self.clone(), boxes.clone(), finish.clone(), box_id.to_owned());
            Rc::new(move || {
                let Some(summary) = boxes.get(&box_id) else {
                    return finish(refuse(409, "BOX_PROVISIONING_FAILED", "The box's record disappeared while it was starting."));
                };
                match summary.state {
                    BoxState::Ready => {
                        let ssh = tools.linked().and_then(|connection| connection.ssh.clone());
                        let (CallerPrincipal::Agent(agent), Some(ssh)) = (&principal, ssh) else { return finish(Ok(summary)) };
                        // The chat's alias is issued once the box is ready: answered with it (its wait is bounded).
                        release();
                        let (boxes, finish, thread_id, box_id) = (boxes.clone(), finish.clone(), agent.thread_id.clone(), box_id.clone());
                        rt::spawn(async move {
                            match ssh.settled(&thread_id, &box_id).await {
                                Ok(alias) => finish(Ok(with_ssh(boxes.get(&box_id).unwrap_or(summary), alias))),
                                Err(_) => finish(Ok(summary)),
                            }
                        })
                        .detach();
                    }
                    BoxState::Destroyed | BoxState::Destroying | BoxState::DestroyFailed => {
                        // The failed step says why ("no instances available"); the state reason only says what happens next
                        // ("Destroying…").
                        let failed = summary.setup.iter().find(|step| step.state == BoxSetupStepState::Failed);
                        let step = failed.and_then(|step| Some((&step.label, step.message.as_ref().filter(|message| !message.is_empty())?)));
                        let why = match step {
                            Some((label, message)) => format!("{label}: {message}"),
                            None => summary
                                .state_reason
                                .clone()
                                .unwrap_or_else(|| summary.destroyed_reason.map_or(summary.state.as_str(), |reason| reason.as_str()).to_owned()),
                        };
                        let why = clip(why.trim_end_matches(['.', '…']), MAX_MESSAGE_CHARS);
                        finish(refuse(409, "BOX_PROVISIONING_FAILED", format!("The box did not start: {why}.")));
                    }
                    _ => {}
                }
            })
        };
        let expired = finish.clone();
        let late = Box::new(move || {
            let minutes = rt::num::round_i64(timeout_ms as f64 / 60_000.0);
            expired(refuse(504, "BOX_NOT_READY", format!("The box was not ready within {minutes} minutes.")));
        });
        wait.timer.replace(Some(self.clock.set_timer(late, timeout_ms)));
        if let Some(signal) = &options.signal {
            if signal.aborted() {
                finish(Err(cancelled("The wait was cancelled.")));
                return wait.answer.promise().await;
            }
            let aborted = finish.clone();
            wait.aborts.set(Some(signal.on_abort(move |_| aborted(Err(cancelled("The wait was cancelled."))))));
        }
        let (changing, id) = (check.clone(), box_id.to_owned());
        let subscription = boxes.on_change(Rc::new(move |changed| {
            if changed == id {
                changing();
            }
        }));
        wait.unsubscribe.replace(Some(subscription));
        check();
        wait.answer.promise().await
    }

    /// Run a command in an owned, ready box: in the foreground (output tails returned) or as a background job.
    pub async fn exec(self: &Rc<Self>, box_id: &str, request: BoxExecRequest, options: BoxCallOptions) -> BoxOutcome<BoxExecResult> {
        let connection = self.ready_connection(&options.principal.unwrap_or_default(), box_id)?;
        let sys = connection.sys();
        let shell = request.shell.unwrap_or_else(|| default_shell(sys.os));
        let Some(argv) = shell_argv(shell, sys.os, &request.command) else {
            return refuse(400, "INVALID_ARGUMENT", format!("The {shell} shell exists only on Windows boxes; this box runs {}.", sys.os));
        };
        let Some(cwd) = box_path_for(&sys, request.cwd.as_deref()) else { return refuse(400, "INVALID_ARGUMENT", "cwd is not a usable path.") };
        if is_aborted(options.signal.as_ref()) {
            return Err(cancelled("The call was cancelled."));
        }
        if request.background {
            return self.start_job(box_id, &connection, shell, argv, cwd).await;
        }
        self.run_foreground(&connection, shell, argv, cwd, request.timeout_seconds.saturating_mul(1000), options.signal).await
    }

    /// A background job's state and output tail. `wait_ms` > 0 waits (event-driven) until it exits, the wait ends or the call is
    /// aborted. A job this daemon does not follow (it restarted) is followed again from the box's buffer.
    pub async fn job_output(self: &Rc<Self>, box_id: &str, job_id: &str, wait_ms: i64, options: BoxCallOptions) -> BoxOutcome<BoxJobOutput> {
        self.owned(&options.principal.unwrap_or_default(), box_id)?;
        let recovering = self.recoveries.borrow().contains_key(&format!("{box_id}|{job_id}"));
        let known = self.jobs.borrow().get(job_id).filter(|job| job.box_id == box_id && !recovering).cloned();
        let job = match known {
            Some(job) => job,
            None => self.recover_job(box_id, job_id).await?,
        };
        if wait_ms > 0 && job.is_followed() {
            let waiting = job.clone();
            self.wait_for(&job, Rc::new(move || !waiting.is_followed()), wait_ms, options.signal.as_ref()).await;
        }
        Ok(job.snapshot())
    }

    /// Copy a file or directory from the calling chat's project into an owned box.
    pub async fn upload(
        self: &Rc<Self>,
        box_id: &str,
        request: BoxTransferRequest,
        options: BoxCallOptions,
    ) -> Result<BoxOutcome<BoxTransferResult>> {
        unhandled(self.upload_step(box_id, &request, options).await)
    }

    /// Copy a file or directory from an owned box into the calling chat's project. `local_path` is the new item's path: an
    /// existing file is replaced, an existing directory is refused. Written to a temporary sibling first and renamed into place,
    /// so a failed download leaves nothing half done.
    pub async fn download(
        self: &Rc<Self>,
        box_id: &str,
        request: BoxTransferRequest,
        options: BoxCallOptions,
    ) -> Result<BoxOutcome<BoxTransferResult>> {
        unhandled(self.download_step(box_id, &request, options).await)
    }

    /// `show_image` in a box chat: one regular file of the calling chat's OWN project box (never a
    /// temporary box or another project's) as the agent there names it (absolute, or from the box user's home), symlinks followed
    /// inside the box, read whole up to `max_bytes`. Nothing is written anywhere; what the bytes are is the caller's to check.
    pub async fn read_chat_file(&self, remote_path: &str, max_bytes: i64, options: BoxCallOptions) -> Result<BoxOutcome<BoxChatFile>> {
        unhandled(self.read_chat_file_step(remote_path, max_bytes, options).await)
    }

    /// Expose an owned box's port where the calling chat can reach it (reused for the same port; closed when the box goes): on a
    /// host loopback port, or, for a box project's chat, on its project box's loopback, plus a host loopback port while its
    /// Browser tab runs on the host. Refused rather than answered with a URL the chat could not open.
    pub async fn forward_port(self: &Rc<Self>, box_id: &str, port: i64, options: BoxCallOptions) -> Result<BoxOutcome<BoxForwardResult>> {
        unhandled(self.forward_port_step(box_id, port, options).await)
    }

    // Files

    async fn upload_step(self: &Rc<Self>, box_id: &str, request: &BoxTransferRequest, options: BoxCallOptions) -> Step<BoxTransferResult> {
        let principal = options.principal.unwrap_or_default();
        let signal = options.signal.as_ref();
        let project = self.chat_project(&principal)?;
        let connection = self.ready_connection(&principal, box_id)?;
        if let Some(project_box) = &project.fs {
            return Ok(self.upload_from_box_project(project_box, &project.root, &connection, request, signal).await?);
        }
        let local = inside_project(&project.root, &request.local_path).await?;
        let remote = remote_path_for(&connection.sys(), &request.remote_path)?;
        let Ok(stats) = fs::lstat(&local).await else {
            return refuse(404, "NOT_FOUND", format!("Nothing at local_path {}.", clip(&request.local_path, 200)));
        };
        let counter = ByteCounter::new(None);
        let sent = async {
            if stats.is_file() {
                let source = fs::create_read_stream(&local, ReadStreamOptions::default());
                let reading = source.clone();
                abort_with(signal, move || reading.destroy_with(Error::new("cancelled")));
                let (link, to, output) = (connection.clone(), remote.clone(), counter.output());
                let write = BoxWriteFileOptions { mkdirs: Some(true), mode: Some(stats.mode & 0o777) };
                relay(&source, &counter.stream, rt::spawn(async move { link.write_file(&to, output.into(), write).await })).await?;
                return Ok(BoxTransferKind::File);
            }
            if stats.is_directory() {
                // The directory's CONTENTS: unpacked into `remote`, which becomes the copy.
                // COPYFILE_DISABLE: macOS bsdtar would add AppleDouble `._*` entries for extended attributes.
                let mut env = rt::env::all();
                env.insert("COPYFILE_DISABLE".into(), "1".into());
                let stdio = [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into();
                let tar = rt::process::spawn("tar", &["-cf", "-", "-C", &local, "."], SpawnOptions { stdio, env: Some(env), ..Default::default() })?;
                let exited = process_exit(&tar);
                let packing = tar.clone();
                abort_with(signal, move || {
                    packing.kill(SIGTERM);
                });
                tar.stdout().pipe(&counter.stream);
                if let Err(error) = connection.write_tar(&remote, counter.output(), Default::default()).await {
                    tar.kill(SIGTERM);
                    let _ = exited.await;
                    return Err(error.into());
                }
                let ended = exited.await?;
                if ended.code != Some(0) {
                    return Err(unread_directory(&ended).into());
                }
                return Ok(BoxTransferKind::Directory);
            }
            refuse(400, "INVALID_ARGUMENT", "local_path must be a file or a directory.")
        };
        let kind = caught(sent.await, |error| {
            if is_aborted(signal) {
                return cancelled(UPLOAD_CANCELLED);
            }
            transfer_failed("The upload failed", &error)
        })?;
        Ok(BoxTransferResult { kind, bytes: counter.bytes(), local_path: local, remote_path: remote })
    }

    async fn download_step(self: &Rc<Self>, box_id: &str, request: &BoxTransferRequest, options: BoxCallOptions) -> Step<BoxTransferResult> {
        let principal = options.principal.unwrap_or_default();
        let signal = options.signal.as_ref();
        let project = self.chat_project(&principal)?;
        let connection = self.ready_connection(&principal, box_id)?;
        if let Some(project_box) = &project.fs {
            return Ok(self.download_into_box_project(project_box, &project.root, &connection, request, signal).await?);
        }
        let target = inside_project(&project.root, &request.local_path).await?;
        let project_root = assert_inside_fs_root(&project.root, &project.root).await?;
        if target == project_root {
            return Err(project_itself().into());
        }
        // A box's bytes never land in git metadata: a planted config (core.fsmonitor) or hook would run on the host the next time
        // anything runs git in the project.
        if inside_git_metadata(&project_root, &request.local_path, &target, None).await? {
            return refuse(403, "PERMISSION_DENIED", GIT_METADATA_REFUSAL);
        }
        let remote = remote_path_for(&connection.sys(), &request.remote_path)?;
        let remote_stat = remote_item(&connection, &remote, signal).await?;
        let directory = remote_stat.kind == BoxFsKind::Dir;
        let existing = fs::lstat(&target).await.ok();
        if let Some(existing) = existing.filter(|existing| directory || !existing.is_file()) {
            return Err(already_exists(existing.is_directory()).into());
        }
        let parent = path::dirname(&target);
        let id = self.new_id();
        let counter = ByteCounter::new(Some(BOX_DOWNLOAD_MAX_BYTES));
        let staging: RefCell<Option<String>> = RefCell::default();
        let written = async {
            fs::mkdir(&parent, MkdirOptions::RECURSIVE).await?;
            if !directory {
                let staged = path::join(&[parent.as_str(), &format!(".orq-download-{id}")]);
                staging.replace(Some(staged.clone()));
                let source = connection.read_file(&remote, bounded_read(remote_stat.size, BOX_DOWNLOAD_MAX_BYTES, signal)).await?;
                let reading = source.clone();
                abort_with(signal, move || reading.destroy_with(Error::new("cancelled")));
                let write = WriteStreamOptions { mode: Some(file_mode(remote_stat.mode)), flags: Some("wx"), ..Default::default() };
                pipeline(&[&source, &counter.stream, &fs::create_write_stream(&staged, write)]).await?;
                fs::rename(&staged, &target).await?;
                staging.take();
                return Ok(BoxTransferKind::File);
            }
            let staged = fs::mkdtemp(&path::join(&[parent.as_str(), ".orq-download-"])).await?;
            staging.replace(Some(staged.clone()));
            let source = connection.read_tar(&remote, Default::default()).await?;
            let reading = source.clone();
            abort_with(signal, move || reading.destroy_with(Error::new("cancelled")));
            unpack_on_host(&source, &counter, &staged).await?;
            let Some(item) = unpacked_item(&connection, &remote, &staged, signal, &HostGitMetadataFs).await? else {
                return refuse(400, "INVALID_ARGUMENT", NOT_A_DIRECTORY_REFUSAL);
            };
            // A directory that carries git metadata (a `.git`, or is itself a git directory) would bring its config and hooks onto
            // the host: refused whole, nothing is moved into the project.
            if contains_git_metadata(&item, None).await? {
                return refuse(403, "PERMISSION_DENIED", GIT_TREE_REFUSAL);
            }
            fs::rename(&item, &target).await?;
            staging.take();
            // The download is written: removing the emptied staging directory is best effort.
            if item != staged
                && let Err(error) = fs::rm(&staged, RmOptions::RECURSIVE_FORCE).await
            {
                self.warn("boxes: a download's emptied staging directory could not be removed", &error);
            }
            Ok(BoxTransferKind::Directory)
        };
        let outcome = caught(written.await, |error| {
            if is_aborted(signal) {
                return cancelled(DOWNLOAD_CANCELLED);
            }
            if counter.over() {
                return too_large();
            }
            transfer_failed("The download failed", &error)
        });
        let left = staging.take();
        if let Some(left) = left {
            let _ = fs::rm(&left, RmOptions::RECURSIVE_FORCE).await;
        }
        Ok(BoxTransferResult { kind: outcome?, bytes: counter.bytes(), local_path: target, remote_path: remote })
    }

    async fn read_chat_file_step(&self, remote_path: &str, max_bytes: i64, options: BoxCallOptions) -> Step<BoxChatFile> {
        if !self.available() {
            return Err(disabled().into());
        }
        let signal = options.signal.as_ref();
        let project = self.chat_project(&options.principal.unwrap_or_default())?;
        let Some(project_box) = project.fs else {
            return refuse(400, "INVALID_ARGUMENT", "This chat runs on the host, not in a box.");
        };
        let connection = &project_box.connection;
        if !connection.connected() {
            return Err(project_box_refusal(&project_box.not_connected()).into());
        }
        let remote = box_path_for(&connection.sys(), Some(remote_path)).filter(|_| !str16::trim(remote_path).is_empty());
        let Some(remote) = remote else { return refuse(400, "INVALID_ARGUMENT", "path is not a usable path.") };
        let read = async {
            let stat =
                connection.request(box_methods::FsStat, BoxFsStatParams { path: remote.clone(), follow_symlinks: Some(true) }, with_signal(signal));
            let Some(stat) = stat.await? else { return refuse(404, "NOT_FOUND", "file not found.") };
            if stat.kind != BoxFsKind::File {
                return refuse(400, "INVALID_ARGUMENT", "not a regular file.");
            }
            if stat.size > max_bytes {
                return refuse(413, "TOO_LARGE", format!("the file is {} bytes; at most {max_bytes}.", stat.size));
            }
            // One byte past the cap at most: a file that grew trips it.
            let source = connection.read_file(&remote, bounded_read(stat.size, max_bytes, signal)).await?;
            let reading = source.clone();
            abort_with(signal, move || reading.destroy_with(Error::new("cancelled")));
            let mut bytes: Vec<u8> = Vec::new();
            let mut chunks = source.iter();
            while let Some(chunk) = chunks.next().await {
                bytes.extend_from_slice(&chunk?);
                if bytes.len() as i64 > max_bytes {
                    source.destroy();
                    return refuse(413, "TOO_LARGE", format!("the file is over {max_bytes} bytes."));
                }
            }
            Ok(BoxChatFile { bytes: bytes.into() })
        };
        let outcome = caught(read.await, |error| {
            if is_aborted(signal) {
                return cancelled("The call was cancelled.");
            }
            transfer_failed("The box could not read the file", &error)
        });
        Ok(outcome?)
    }

    // Port forwards

    async fn forward_port_step(self: &Rc<Self>, box_id: &str, port: i64, options: BoxCallOptions) -> Step<BoxForwardResult> {
        let principal = options.principal.unwrap_or_default();
        let connection = self.ready_connection(&principal, box_id)?;
        let project_path = match &principal {
            CallerPrincipal::Agent(agent) => agent.project_path.as_str(),
            _ => "",
        };
        // The project's box is gone or away: no URL in it, and a host one would not be reachable from it.
        let ProjectFsLocation::Box { box_id: project_box_id, .. } = self.locate(project_path)? else {
            let host = self.host_forward(&principal, box_id, &connection, port).await?;
            let host_port = host.host_port();
            return Ok(BoxForwardResult {
                url: loopback_url(host_port),
                browser_url: None,
                host_port: Some(host_port.into()),
                box_port: host.box_port().into(),
                project_box_port: None,
            });
        };
        let in_project_box = self.project_box_forward(&principal, box_id, &connection, port, &project_box_id).await?.box_port();
        let mut result = BoxForwardResult {
            url: loopback_url(in_project_box),
            browser_url: None,
            host_port: None,
            box_port: port,
            project_box_port: Some(in_project_box.into()),
        };
        let browser_runs_in_box = self.linked().and_then(|connection| connection.browser_runs_in_box.clone());
        if browser_runs_in_box.is_some_and(|runs_in_box| runs_in_box(project_path)) {
            return Ok(result);
        }
        // The Browser tab of this project runs on the host: it needs a host loopback port too.
        let host_port = self.host_forward(&principal, box_id, &connection, port).await?.host_port();
        result.browser_url = Some(loopback_url(host_port));
        result.host_port = Some(host_port.into());
        Ok(result)
    }

    /// Around the awaits of [`TemporaryBoxTools::forward_port`]: the box is still the caller's, ready, and not being cleaned up.
    /// Forwards are made only then, and put in the box's map at once, so a box's cleanup closes every forward made for it; a call
    /// that finds the box gone after its forward opened refuses (the cleanup closed it).
    fn still_forwardable(&self, principal: &CallerPrincipal, box_id: &str) -> BoxOutcome<()> {
        let found = self.owned(principal, box_id)?;
        if found.state != BoxState::Ready {
            return refuse(409, "BOX_NOT_READY", not_ready_message(&found));
        }
        if self.closing.borrow().contains_key(box_id) {
            return refuse(409, "BOX_NOT_READY", "The box is going away; its port forwards were closed.");
        }
        Ok(())
    }

    /// The listener in the project box `project_box_id` piping to the temporary box's `port` (made on first use).
    async fn project_box_forward(
        self: &Rc<Self>,
        principal: &CallerPrincipal,
        box_id: &str,
        connection: &Rc<dyn BoxConnection>,
        port: i64,
        project_box_id: &str,
    ) -> BoxOutcome<Rc<dyn ProjectBoxForward>> {
        let Some(owner) = self.linked().and_then(|connection| connection.project_forwards.clone()) else {
            return refuse(
                400,
                "BOX_UNSUPPORTED",
                "This chat's project runs in a box of its own, and forwarding into it is not available here: a host URL would not be reachable from it.",
            );
        };
        let known = self.project_forwards.borrow().get(box_id).and_then(|ports| Some((ports.clone(), ports.borrow().get(&port)?.clone())));
        // One that ended with its project box (destroyed, another box now, or refused on a reconnect) is made again.
        let mut settled = None;
        if let Some((ports, known)) = known {
            match known.clone().await {
                Ok(forward) => {
                    let alive = forward.alive().await;
                    settled = Some((known, forward, alive));
                }
                Err(_) => forget_forward(&ports, port, &known),
            }
        }
        self.still_forwardable(principal, box_id)?;
        if let Some((known, forward, alive)) = settled
            && (!alive || forward.project_box_id() != project_box_id)
        {
            let ports = self.project_forwards.borrow().get(box_id).cloned();
            if let Some(ports) = ports {
                forget_forward(&ports, port, &known);
            }
            rt::spawn(async move {
                let _ = forward.close().await;
            })
            .detach();
        }
        let ports = self.project_forwards.borrow_mut().entry(box_id.to_owned()).or_default().clone();
        let existing = ports.borrow().get(&port).cloned();
        let forward = match existing {
            Some(forward) => forward,
            None => {
                if ports.borrow().len() >= MAX_FORWARDS_PER_BOX {
                    return Err(forward_limit());
                }
                let forward = match rt::net::port(port) {
                    Ok(box_port) => {
                        let connection = connection.clone();
                        let upstream: ProjectBoxUpstream = Rc::new(move || {
                            let connection = connection.clone();
                            Box::pin(async move { connection.open_tcp(box_port, None).await })
                        });
                        owner.open(project_box_id, box_port, upstream, Default::default())
                    }
                    Err(error) => Promise::resolved(Err(error)),
                };
                ports.borrow_mut().insert(port, forward.clone());
                forget_failed(&ports, port, &forward);
                forward
            }
        };
        match forward.clone().await {
            Ok(opened) => self.still_forwardable(principal, box_id).map(|()| opened),
            Err(error) => {
                forget_forward(&ports, port, &forward);
                if let Some(unavailable) = error.downcast_ref::<BoxFsUnavailableError>() {
                    return Err(project_box_refusal(unavailable));
                }
                let failure = error.downcast_ref::<ProjectBoxForwardError>();
                if failure.is_some_and(|failure| failure.code == ProjectBoxForwardErrorCode::ProjectBoxNotConnected) {
                    return refuse(
                        409,
                        "BOX_NOT_READY",
                        "This chat's project runs in a box of its own, which is not connected right now (reconnecting…): the port could not be forwarded into it. Try again shortly.",
                    );
                }
                let why = clip(error.message(), 300);
                refuse(502, "BOX_FORWARD_FAILED", format!("The port could not be opened in this chat's project box: {why}"))
            }
        }
    }

    /// A host loopback port piping to the box's `port` (made on first use).
    async fn host_forward(
        self: &Rc<Self>,
        principal: &CallerPrincipal,
        box_id: &str,
        connection: &Rc<dyn BoxConnection>,
        port: i64,
    ) -> BoxOutcome<Rc<dyn BoxHostForward>> {
        // A box project's call comes here after awaiting its project box's forward: the box may have gone since.
        self.still_forwardable(principal, box_id)?;
        let ports = self.forwards.borrow_mut().entry(box_id.to_owned()).or_default().clone();
        let existing = ports.borrow().get(&port).cloned();
        let forward = match existing {
            Some(forward) => forward,
            None => {
                if ports.borrow().len() >= MAX_FORWARDS_PER_BOX {
                    return Err(forward_limit());
                }
                let connection = connection.clone();
                let forward = rt::spawn(async move { connection.forward_to_host(rt::net::port(port)?, Default::default()).await });
                ports.borrow_mut().insert(port, forward.clone());
                forget_failed(&ports, port, &forward);
                forward
            }
        };
        match forward.clone().await {
            Ok(opened) => self.still_forwardable(principal, box_id).map(|()| opened),
            Err(error) => {
                forget_forward(&ports, port, &forward);
                refuse(502, "BOX_FORWARD_FAILED", format!("The port could not be forwarded: {}", clip(error.message(), 300)))
            }
        }
    }

    // Internals

    /// The ownership rule: the box, if this principal may reach it.
    fn owned(&self, principal: &CallerPrincipal, box_id: &str) -> BoxOutcome<BoxSummary> {
        let connection = self.linked().ok_or_else(disabled)?;
        if matches!(principal, CallerPrincipal::External { .. }) {
            return refuse(403, "PERMISSION_DENIED", "The box tools are for agent chats only.");
        }
        let found = connection.boxes.get(box_id).filter(|summary| summary.purpose == BoxPurpose::Temporary).ok_or_else(not_found)?;
        match principal {
            CallerPrincipal::Agent(agent) if found.thread_id.as_ref() != Some(&agent.thread_id) => Err(not_found()),
            _ => Ok(found),
        }
    }

    /// An owned box that is ready and connected, as its connection.
    fn ready_connection(&self, principal: &CallerPrincipal, box_id: &str) -> BoxOutcome<Rc<dyn BoxConnection>> {
        let found = self.owned(principal, box_id)?;
        if found.state != BoxState::Ready {
            return refuse(409, "BOX_NOT_READY", not_ready_message(&found));
        }
        self.box_link(box_id)
    }

    /// A box's connection, while it is connected.
    fn box_link(&self, box_id: &str) -> BoxOutcome<Rc<dyn BoxConnection>> {
        let connection = self.linked().and_then(|connection| connection.hub.get(box_id));
        connection
            .filter(|connection| connection.connected())
            .ok_or_else(|| refusal(409, "BOX_NOT_READY", "The box is not connected right now (reconnecting…); try again shortly."))
    }

    /// Where a project's files live; a box project's box must be reachable.
    fn locate(&self, project_path: &str) -> Step<ProjectFsLocation> {
        let registry = self.linked().and_then(|connection| connection.registry.clone());
        locate_project_fs(registry.as_deref(), project_path).map_err(|error| match error.downcast_ref::<BoxFsUnavailableError>() {
            Some(unavailable) => project_box_refusal(unavailable).into(),
            None => error.into(),
        })
    }

    /// The calling chat's project; a box project's box must be connected.
    fn chat_project(&self, principal: &CallerPrincipal) -> Step<ChatProject> {
        let CallerPrincipal::Agent(agent) = principal else {
            return refuse(403, "PERMISSION_DENIED", "Files move between a box and the project of the agent chat that owns it.");
        };
        if agent.project_path.is_empty() {
            return refuse(400, "NO_PROJECT", "This chat has no project, so there is nowhere on the host to move files from or to.");
        }
        let fs = match self.locate(&agent.project_path)? {
            ProjectFsLocation::Box { fs, .. } => Some(fs),
            ProjectFsLocation::Host => None,
        };
        Ok(ChatProject { root: agent.project_path.clone(), fs })
    }

    /// [`TemporaryBoxTools::upload`] from a box project: the source is read in the project box (a file as its bytes, a directory as
    /// the project box's `tar` of its contents) and streamed on into the temporary box.
    async fn upload_from_box_project(
        self: &Rc<Self>,
        project_box: &BoxProjectFs,
        root: &str,
        connection: &Rc<dyn BoxConnection>,
        request: &BoxTransferRequest,
        signal: Option<&AbortSignal>,
    ) -> BoxOutcome<BoxTransferResult> {
        self.remove_left_staging(project_box.box_id()).await;
        let uploaded = async {
            let local = inside_box_project(project_box, root, &request.local_path).await?;
            let remote = remote_path_for(&connection.sys(), &request.remote_path)?;
            let Some(stats) = project_box.stat(&local, ProjectFsStatOptions::LSTAT).await? else {
                return refuse(404, "NOT_FOUND", format!("Nothing at local_path {}.", clip(&request.local_path, 200)));
            };
            if !matches!(stats.kind, BoxFsKind::File | BoxFsKind::Dir) {
                return refuse(400, "INVALID_ARGUMENT", "local_path must be a file or a directory.");
            }
            let counter = ByteCounter::new(None);
            let sent = async {
                let (link, to, output) = (connection.clone(), remote.clone(), counter.output());
                if stats.kind == BoxFsKind::File {
                    let source = project_box.read_stream(&local, ProjectFsReadOptions { signal: signal.cloned(), ..Default::default() }).await?;
                    let reading = source.clone();
                    abort_with(signal, move || reading.destroy_with(Error::new("cancelled")));
                    let write = BoxWriteFileOptions { mkdirs: Some(true), mode: Some(stats.mode & 0o777) };
                    relay(&source, &counter.stream, rt::spawn(async move { link.write_file(&to, output.into(), write).await })).await?;
                    return Ok(BoxTransferKind::File);
                }
                // The directory's CONTENTS (`tar -cf - .` in it, as on the host): unpacked into `remote`, which becomes the copy.
                // macOS's bsdtar would add AppleDouble `._*` entries for extended attributes unless told not to.
                let os = project_box.connection.sys().os;
                let tar = project_box.exec(BoxExecOptions {
                    command: if os == BoxOs::Win32 { "tar.exe" } else { "tar" }.into(),
                    args: vec!["-cf".into(), "-".into(), ".".into()],
                    cwd: Some(local.clone()),
                    env: (os == BoxOs::Darwin).then(|| IndexMap::from([("COPYFILE_DISABLE".to_owned(), "1".to_owned())])),
                    ..Default::default()
                })?;
                tar.stdin().end();
                let exited = box_process_exit(&tar);
                let (packing, through) = (tar.clone(), counter.stream.clone());
                abort_with(signal, move || {
                    packing.kill(Some(SIGTERM));
                    through.destroy_with(Error::new("cancelled"));
                });
                let write = rt::spawn(async move { link.write_tar(&to, output, Default::default()).await });
                if let Err(error) = relay(&tar.stdout(), &counter.stream, write).await {
                    tar.kill(Some(SIGTERM));
                    let _ = exited.await;
                    return Err(error.into());
                }
                let ended = exited.await?;
                if ended.code != Some(0) {
                    if !project_box.connection.connected() {
                        return Err(project_box_refusal(&project_box.not_connected()).into());
                    }
                    return Err(unread_directory(&ended).into());
                }
                Ok(BoxTransferKind::Directory)
            };
            let kind = sent.await.map_err(|stop| match stop {
                Stop::Threw(_) if is_aborted(signal) => cancelled(UPLOAD_CANCELLED).into(),
                stop => stop,
            })?;
            Ok(BoxTransferResult { kind, bytes: counter.bytes(), local_path: local, remote_path: remote })
        };
        caught(uploaded.await, |error| box_project_failure(project_box, "The upload failed", &error))
    }

    /// [`TemporaryBoxTools::download`] into a box project, with the host's rules checked in the project box: a file streamed into a
    /// staging sibling there, a directory unpacked there by its `write_tar`, then renamed into place (the staging is removed on
    /// every failure; one the project box could not remove is removed later, [`TemporaryBoxTools::remove_staging`], and a refusal
    /// names it).
    async fn download_into_box_project(
        self: &Rc<Self>,
        project_box: &BoxProjectFs,
        root: &str,
        connection: &Rc<dyn BoxConnection>,
        request: &BoxTransferRequest,
        signal: Option<&AbortSignal>,
    ) -> BoxOutcome<BoxTransferResult> {
        self.remove_left_staging(project_box.box_id()).await;
        let staging: RefCell<Option<String>> = RefCell::default();
        let outcome = self.stage_into_box_project(project_box, root, connection, request, signal, &staging).await;
        let Some(left) = staging.take() else { return outcome };
        if self.remove_staging(project_box, &left).await {
            return outcome;
        }
        // An unscanned tree may sit in the project until then: the agent is told where.
        outcome.map_err(|refusal| BoxRefusal {
            message: format!(
                "{} The staging directory {left} could not be removed; it is removed once the project's box allows it.",
                refusal.message
            ),
            ..refusal
        })
    }

    /// [`TemporaryBoxTools::download_into_box_project`] up to its cleanup: `staging` is what is still to be removed.
    async fn stage_into_box_project(
        self: &Rc<Self>,
        project_box: &BoxProjectFs,
        root: &str,
        connection: &Rc<dyn BoxConnection>,
        request: &BoxTransferRequest,
        signal: Option<&AbortSignal>,
        staging: &RefCell<Option<String>>,
    ) -> BoxOutcome<BoxTransferResult> {
        let git_fs = BoxGitMetadataFs(project_box.clone());
        let counter = ByteCounter::new(Some(BOX_DOWNLOAD_MAX_BYTES));
        let written = async {
            let target = inside_box_project(project_box, root, &request.local_path).await?;
            let project_root = project_box.assert_inside(root, root).await?;
            if target == project_root {
                return Err(project_itself().into());
            }
            // Git in the project box runs that config and those hooks just the same.
            if inside_git_metadata(&project_root, &request.local_path, &target, Some(&git_fs)).await? {
                return refuse(403, "PERMISSION_DENIED", GIT_METADATA_REFUSAL);
            }
            let remote = remote_path_for(&connection.sys(), &request.remote_path)?;
            let remote_stat = remote_item(connection, &remote, signal).await?;
            let directory = remote_stat.kind == BoxFsKind::Dir;
            let existing = git_fs.kind(&target).await?;
            if let Some(existing) = existing.filter(|existing| directory || *existing != GitEntryKind::File) {
                return Err(already_exists(existing == GitEntryKind::Dir).into());
            }
            let parent = path::dirname(&target);
            let staged = path::join(&[parent.as_str(), &format!(".orq-download-{}", self.new_id())]);
            staging.replace(Some(staged.clone()));
            project_box.mkdir(&parent, ProjectFsMkdirOptions { recursive: true }).await?;
            let output = counter.output();
            if !directory {
                let source = connection.read_file(&remote, bounded_read(remote_stat.size, BOX_DOWNLOAD_MAX_BYTES, signal)).await?;
                let reading = source.clone();
                abort_with(signal, move || reading.destroy_with(Error::new("cancelled")));
                let (fs, to) = (project_box.clone(), staged.clone());
                let write = ProjectFsWriteOptions { mode: Some(file_mode(remote_stat.mode)), ..Default::default() };
                relay(&source, &counter.stream, rt::spawn(async move { fs.write_file(&to, output.into(), write).await })).await?;
                project_box.rename(&staged, &target, Default::default()).await?;
                staging.take();
                return Ok(BoxTransferResult { kind: BoxTransferKind::File, bytes: counter.bytes(), local_path: target, remote_path: remote });
            }
            project_box.mkdir(&staged, Default::default()).await?;
            let source = connection.read_tar(&remote, Default::default()).await?;
            let reading = source.clone();
            abort_with(signal, move || reading.destroy_with(Error::new("cancelled")));
            // Unpacked by the project box's tar into the fresh staging directory (the host's rules: no members out of it, links
            // cannot redirect writes into existing paths there).
            let (link, to) = (project_box.connection.clone(), project_box.to_box(&staged)?);
            relay(&source, &counter.stream, rt::spawn(async move { link.write_tar(&to, output, Default::default()).await })).await?;
            let Some(item) = unpacked_item(connection, &remote, &staged, signal, &git_fs).await? else {
                return refuse(400, "INVALID_ARGUMENT", NOT_A_DIRECTORY_REFUSAL);
            };
            if contains_git_metadata(&item, Some(&git_fs)).await? {
                return refuse(403, "PERMISSION_DENIED", GIT_TREE_REFUSAL);
            }
            project_box.rename(&item, &target, Default::default()).await?;
            staging.take();
            // The download is written: removing the emptied staging directory is best effort.
            if item != staged {
                self.remove_staging(project_box, &staged).await;
            }
            Ok(BoxTransferResult { kind: BoxTransferKind::Directory, bytes: counter.bytes(), local_path: target, remote_path: remote })
        };
        caught(written.await, |error| {
            if is_aborted(signal) {
                return cancelled(DOWNLOAD_CANCELLED);
            }
            if counter.over() {
                return too_large();
            }
            box_project_failure(project_box, "The download failed", &error)
        })
    }

    /// Remove a download's staging path in a project box; false when it could not. One it could not remove (its link dropped, or the
    /// box refused: a busy or locked file) is remembered and removed when that box reconnects or the next transfer uses it, so an
    /// unscanned tree is not left in the project; it is forgotten when the box is destroyed. Like a host download's staging when the
    /// daemon exits mid-transfer, one still remembered when the daemon stops stays behind.
    async fn remove_staging(self: &Rc<Self>, project_box: &BoxProjectFs, path: &str) -> bool {
        let Err(error) = project_box.rm(path, ProjectFsRmOptions { recursive: true, force: true }).await else { return true };
        self.leave_staging(project_box, path, error.is::<BoxFsUnavailableError>());
        false
    }

    fn leave_staging(self: &Rc<Self>, project_box: &BoxProjectFs, path: &str, link_dropped: bool) {
        let box_id = project_box.box_id().to_owned();
        let known = self.left_staging.borrow().get(&box_id).cloned();
        let left = known.unwrap_or_else(|| {
            let (tools, id) = (self.clone(), box_id.clone());
            let unsubscribe = project_box.connection.on_status(Rc::new(move |connected| {
                if connected {
                    tools.retry_left_staging(&id);
                }
            }));
            let left = Rc::new(LeftStaging { fs: project_box.clone(), paths: RefCell::default(), unsubscribe });
            self.left_staging.borrow_mut().insert(box_id.clone(), left.clone());
            left
        });
        left.paths.borrow_mut().insert(path.to_owned());
        // The link may have come back before this was remembered.
        if link_dropped && project_box.connection.connected() {
            self.retry_left_staging(&box_id);
        }
    }

    fn retry_left_staging(self: &Rc<Self>, box_id: &str) {
        let (tools, box_id) = (self.clone(), box_id.to_owned());
        rt::spawn(async move { tools.remove_left_staging(&box_id).await }).detach();
    }

    /// The staging paths a project box could not remove, removed now (each starts at once); those failing again wait for the next
    /// reconnect or transfer.
    async fn remove_left_staging(self: &Rc<Self>, box_id: &str) {
        let Some(left) = self.left_staging.borrow().get(box_id).cloned() else { return };
        let paths: Vec<String> = left.paths.borrow().iter().cloned().collect();
        let removals = paths.into_iter().map(|path| {
            let (tools, left) = (self.clone(), left.clone());
            async move {
                match left.fs.rm(&path, ProjectFsRmOptions { recursive: true, force: true }).await {
                    Ok(()) => {
                        left.paths.borrow_mut().shift_remove(&path);
                    }
                    Err(error) => tools.warn("boxes: a project box's download staging could not be removed yet", &error),
                }
            }
        });
        rt::promise::all_settled(removals).await;
        let all_removed = left.paths.borrow().is_empty();
        if all_removed {
            self.forget_left_staging(box_id, Some(&left));
        }
    }

    /// Stop retrying a project box's leftover staging (all removed, or the box was destroyed). With `only`, unless another took its
    /// place.
    fn forget_left_staging(&self, box_id: &str, only: Option<&Rc<LeftStaging>>) {
        let Some(left) = self.left_staging.borrow().get(box_id).cloned() else { return };
        if only.is_some_and(|only| !Rc::ptr_eq(only, &left)) {
            return;
        }
        left.unsubscribe.off();
        self.left_staging.borrow_mut().shift_remove(box_id);
    }

    // Commands

    async fn run_foreground(
        self: &Rc<Self>,
        connection: &Rc<dyn BoxConnection>,
        shell: BoxShell,
        argv: BoxShellArgv,
        cwd: String,
        timeout_ms: i64,
        signal: Option<AbortSignal>,
    ) -> BoxOutcome<BoxExecResult> {
        let started = self.clock.now();
        let stdout = Rc::new(RefCell::new(OutputTail::new(EXEC_STDOUT_TAIL_BYTES)));
        let stderr = Rc::new(RefCell::new(OutputTail::new(EXEC_STDERR_TAIL_BYTES)));
        let command = argv.command.clone();
        let process = match connection.exec(BoxExecOptions { command: argv.command, args: argv.args, cwd: Some(cwd), ..Default::default() }) {
            Ok(process) => process,
            Err(error) => return refuse(502, "BOX_EXEC_FAILED", format!("The command could not be started: {}", clip(error.message(), 300))),
        };
        // A process error after the answer must never be an unhandled 'error' event.
        process.on_error(|_| {});
        for (stream, tail) in [(process.stdout(), &stdout), (process.stderr(), &stderr)] {
            let tail = tail.clone();
            stream.on_data(move |chunk| tail.borrow_mut().push(chunk));
        }
        let timed_out = Rc::new(Cell::new(false));
        let was_cancelled = Rc::new(Cell::new(false));
        let timers: Rc<RefCell<Vec<TemporaryBoxTimer>>> = Rc::default();
        let set_timer: Rc<dyn Fn(Box<dyn FnOnce()>, i64)> = {
            let (clock, timers) = (self.clock.clone(), timers.clone());
            Rc::new(move |run, ms| {
                let timer = clock.set_timer(run, ms);
                timers.borrow_mut().push(timer);
            })
        };
        let stop: Rc<dyn Fn()> = {
            let (process, set_timer) = (process.clone(), set_timer.clone());
            Rc::new(move || {
                process.kill(Some(SIGTERM));
                let process = process.clone();
                set_timer(
                    Box::new(move || {
                        process.kill(Some(SIGKILL));
                    }),
                    KILL_GRACE_MS,
                );
            })
        };
        let aborts = signal.as_ref().map(|signal| {
            let (was_cancelled, stop) = (was_cancelled.clone(), stop.clone());
            signal.on_abort(move |_| {
                was_cancelled.set(true);
                stop();
            })
        });
        let late = timed_out.clone();
        set_timer(
            Box::new(move || {
                late.set(true);
                stop();
            }),
            timeout_ms,
        );
        let ended: Deferred<Result<BoxExit>> = Deferred::new();
        let exit: Rc<RefCell<Option<BoxExit>>> = Rc::default();
        let open = Rc::new(Cell::new(2));
        for stream in [process.stdout(), process.stderr()] {
            let (ended, exit, open) = (ended.clone(), exit.clone(), open.clone());
            stream.once_end(move || {
                open.set(open.get() - 1);
                let exit = exit.borrow().clone();
                if let Some(exit) = exit.filter(|_| open.get() == 0) {
                    ended.resolve(Ok(exit));
                }
            });
        }
        let failed = ended.clone();
        process.once_error(move |error| {
            failed.reject(error.clone());
        });
        let settling = ended.clone();
        process.once_exit(move |code, exit_signal| {
            let seen = BoxExit { code, signal: exit_signal.map(str::to_owned) };
            exit.replace(Some(seen.clone()));
            if open.get() == 0 {
                settling.resolve(Ok(seen));
                return;
            }
            // Output streams that never end must not hold the answer.
            let settling = settling.clone();
            set_timer(
                Box::new(move || {
                    settling.resolve(Ok(seen));
                }),
                OUTPUT_DRAIN_MS,
            );
        });
        let ended = ended.promise().await;
        for timer in timers.take() {
            self.clock.clear_timer(&timer);
        }
        if let (Some(signal), Some(id)) = (&signal, aborts) {
            signal.off(id);
        }
        let ended = match ended {
            Ok(ended) => ended,
            Err(error) => return Err(not_started(&command, &error)),
        };
        if was_cancelled.get() {
            return Err(cancelled("The call was cancelled; the command was stopped."));
        }
        let result = BoxForegroundResult {
            shell,
            exit_code: ended.code,
            timed_out: timed_out.get(),
            connection_lost: !timed_out.get() && ended.signal.as_deref() == Some("SIGHUP") && !connection.connected(),
            signal: ended.signal,
            duration_ms: (self.clock.now() - started).max(0),
            stdout: stdout.borrow().snapshot(),
            stderr: stderr.borrow().snapshot(),
        };
        Ok(BoxExecResult::Foreground(result))
    }

    async fn start_job(
        self: &Rc<Self>,
        box_id: &str,
        connection: &Rc<dyn BoxConnection>,
        shell: BoxShell,
        argv: BoxShellArgv,
        cwd: String,
    ) -> BoxOutcome<BoxExecResult> {
        let running = self.jobs.borrow().values().filter(|job| job.box_id == box_id && job.running.get()).count();
        if running >= MAX_RUNNING_JOBS_PER_BOX {
            return refuse(409, "JOB_LIMIT", format!("This box already runs {MAX_RUNNING_JOBS_PER_BOX} background jobs; wait for one to finish."));
        }
        let job_id = format!("job-{}", self.new_id());
        let command = argv.command.clone();
        let detach = Some(BoxDetachSpec { proc_id: job_id.clone(), buffer_bytes: None });
        let process = match connection.exec(BoxExecOptions { command: argv.command, args: argv.args, cwd: Some(cwd), detach, ..Default::default() }) {
            Ok(process) => process,
            Err(error) => return refuse(502, "BOX_EXEC_FAILED", format!("The job could not be started: {}", clip(error.message(), 300))),
        };
        let started_at = rt::date::iso(self.clock.now());
        let job = Rc::new(Job::new(job_id.clone(), box_id, Some(started_at.clone())));
        // Held from here on: starts made meanwhile count it, and it is lost with its box like any other.
        self.jobs.borrow_mut().insert(job_id.clone(), job.clone());
        // The spawn report (or an immediate failure) decides the answer; a box that never reports one is taken as started after a
        // deadline (the job then shows what happened).
        let reported: Deferred<Option<Error>> = Deferred::new();
        let overdue = reported.clone();
        let timer = self.clock.set_timer(
            Box::new(move || {
                overdue.resolve(None);
            }),
            SPAWN_REPORT_MS,
        );
        let listening: Rc<RefCell<Vec<Subscription>>> = Rc::default();
        let settle: Rc<dyn Fn(Option<Error>)> = {
            let (clock, listening, reported) = (self.clock.clone(), listening.clone(), reported.clone());
            Rc::new(move |error| {
                clock.clear_timer(&timer);
                listening.take().iter().for_each(Subscription::off);
                reported.resolve(error);
            })
        };
        let (spawned, failed, exited) = (settle.clone(), settle.clone(), settle);
        let subscriptions = vec![
            process.once_spawn(move || spawned(None)),
            process.once_error(move |error| failed(Some(error.clone()))),
            process.once_exit(move |_, _| exited(None)),
        ];
        listening.replace(subscriptions);
        // Output that arrives before the spawn report is the job's too.
        self.follow(&job, connection, &process);
        if let Some(failure) = reported.promise().await {
            job.detach();
            self.jobs.borrow_mut().shift_remove(&job_id);
            return Err(not_started(&command, &failure));
        }
        Ok(BoxExecResult::Background(BoxBackgroundResult { shell, job_id, started_at }))
    }

    /// Collect a job's output from `process`; re-follow from the last offset when the box reconnects.
    fn follow(self: &Rc<Self>, job: &Rc<Job>, connection: &Rc<dyn BoxConnection>, process: &Rc<dyn BoxProcess>) {
        job.detach();
        // A process error once nobody follows it must never be an unhandled 'error' event.
        process.on_error(|_| {});
        let listening: Rc<RefCell<Vec<Subscription>>> = Rc::default();
        let cleanup: Rc<dyn Fn()> = {
            let listening = listening.clone();
            Rc::new(move || listening.take().iter().for_each(Subscription::off))
        };
        let on_data = |stream: Readable| {
            let job = job.clone();
            stream.on_data(move |chunk| {
                job.received.set(job.received.get().saturating_add(chunk.len() as i64));
                job.tail.borrow_mut().push(chunk);
                job.wake();
            })
        };
        let on_exit = {
            let (tools, job, connection, cleanup) = (self.clone(), job.clone(), connection.clone(), cleanup.clone());
            process.on_exit(move |code, exit_signal| {
                job.running.set(false);
                job.exit_code.set(code);
                job.signal.replace(exit_signal.map(str::to_owned));
                job.finished_at.replace(Some(rt::date::iso(tools.clock.now())));
                cleanup();
                job.wake();
                tools.release_job(&job, &connection);
            })
        };
        let on_error = {
            let (job, cleanup) = (job.clone(), cleanup.clone());
            process.on_error(move |error| {
                if !job.running.get() {
                    return;
                }
                job.lose(format!("The job failed in the box: {}", clip(error.message(), 300)));
                cleanup();
                job.wake();
            })
        };
        let on_detached = {
            let (tools, job, connection, cleanup) = (self.clone(), job.clone(), connection.clone(), cleanup.clone());
            process.on_detached(move || {
                cleanup();
                tools.follow_again(&job, &connection);
            })
        };
        let subscriptions = vec![on_data(process.stdout()), on_data(process.stderr()), on_exit, on_error, on_detached];
        listening.replace(subscriptions);
        job.detach.replace(cleanup);
    }

    /// Follow a job again from the last byte seen once the link is back.
    fn follow_again(self: &Rc<Self>, job: &Rc<Job>, connection: &Rc<dyn BoxConnection>) {
        let status: Rc<RefCell<Option<Subscription>>> = Rc::default();
        let unsubscribe: Rc<dyn Fn()> = {
            let status = status.clone();
            Rc::new(move || {
                let subscription = status.take();
                if let Some(subscription) = subscription {
                    subscription.off();
                }
            })
        };
        let (tools, following, link, back) = (self.clone(), job.clone(), connection.clone(), unsubscribe.clone());
        let subscription = connection.on_status(Rc::new(move |connected| {
            if !connected {
                return;
            }
            back();
            match link.attach(&following.job_id, following.received.get()) {
                Ok(process) => tools.follow(&following, &link, &process),
                Err(error) => {
                    following.lose(format!("The box reconnected, but the job could not be followed again: {}", clip(error.message(), 300)));
                    following.wake();
                }
            }
        }));
        status.replace(Some(subscription));
        job.detach.replace(unsubscribe);
    }

    /// The box's buffer of a finished job is freed once its exit is seen here (its tail stays on the host).
    fn release_job(self: &Rc<Self>, job: &Job, connection: &Rc<dyn BoxConnection>) {
        let (tools, connection, proc_id) = (self.clone(), connection.clone(), job.job_id.clone());
        rt::spawn(async move {
            if let Err(error) = connection.request(box_methods::ProcRelease, BoxProcReleaseParams { proc_id }, Default::default()).await {
                tools.warn("boxes: a finished job's buffer could not be released", &error);
            }
        })
        .detach();
    }

    /// [`Self::attach_again`]; concurrent calls for one job share one recovery.
    fn recover_job(self: &Rc<Self>, box_id: &str, job_id: &str) -> Promise<BoxOutcome<Rc<Job>>> {
        let key = format!("{box_id}|{job_id}");
        if let Some(running) = self.recoveries.borrow().get(&key) {
            return running.clone();
        }
        let done = Deferred::new();
        let recovery = done.promise();
        self.recoveries.borrow_mut().insert(key.clone(), recovery.clone());
        let (tools, box_id, job_id) = (self.clone(), box_id.to_owned(), job_id.to_owned());
        rt::spawn(async move {
            let followed = tools.attach_again(&box_id, &job_id).await;
            tools.recoveries.borrow_mut().shift_remove(&key);
            done.resolve(followed);
        })
        .detach();
        recovery
    }

    /// A job the box runs but this daemon does not follow (it restarted): followed again from the box's buffer.
    async fn attach_again(self: &Rc<Self>, box_id: &str, job_id: &str) -> BoxOutcome<Rc<Job>> {
        let unknown = || refusal(404, "JOB_NOT_FOUND", "No background job with that id in this box (a job's record ends when the box is destroyed).");
        if !rt::re!(r"^job-[A-Za-z0-9-]{1,80}$").test(job_id) {
            return Err(unknown());
        }
        let connection = self.box_link(box_id)?;
        let procs = match connection.request(box_methods::ProcList, Default::default(), Default::default()).await {
            Ok(procs) => procs,
            Err(error) => return refuse(502, "BOX_EXEC_FAILED", format!("The box could not list its jobs: {}", clip(error.message(), 300))),
        };
        let info = procs.into_iter().find(|proc| proc.proc_id == job_id).ok_or_else(unknown)?;
        let from = info.buffer_start.max(info.output_bytes.saturating_sub(JOB_OUTPUT_TAIL_BYTES as i64));
        let job = Rc::new(Job::new(job_id.to_owned(), box_id, None));
        job.received.set(from);
        // Running until its exit is seen here, behind the replayed output.
        job.exit_code.set(info.exit_code);
        job.signal.replace(info.signal);
        let process = match connection.attach(job_id, from) {
            Ok(process) => process,
            Err(error) => return refuse(502, "BOX_EXEC_FAILED", format!("The job could not be followed again: {}", clip(error.message(), 300))),
        };
        // Output before `from` is no longer in the box's buffer or was beyond the kept tail.
        job.tail.borrow_mut().total = from;
        self.follow(&job, &connection, &process);
        self.jobs.borrow_mut().insert(job_id.to_owned(), job.clone());
        // The buffered output replays first, then a finished job's exit: wait for them (bounded) so this answer shows them.
        let (replaying, running, output_bytes) = (job.clone(), info.running, info.output_bytes);
        let replayed = Rc::new(move || !replaying.running.get() || (running && replaying.received.get() >= output_bytes));
        self.wait_for(&job, replayed, JOB_REPLAY_MS, None).await;
        Ok(job)
    }

    /// Resolves once `ready()` holds, `ms` passed, or `signal` aborted: woken by the job's events.
    async fn wait_for(&self, job: &Job, ready: Rc<dyn Fn() -> bool>, ms: i64, signal: Option<&AbortSignal>) {
        if ready() || is_aborted(signal) {
            return;
        }
        let finished: Deferred<()> = Deferred::new();
        let (expired, aborted, woken) = (finished.clone(), finished.clone(), finished.clone());
        let timer = self.clock.set_timer(
            Box::new(move || {
                expired.resolve(());
            }),
            ms,
        );
        let aborts = signal.map(|signal| {
            signal.on_abort(move |_| {
                aborted.resolve(());
            })
        });
        let waiter = job.waiters.on(move |()| {
            if ready() {
                woken.resolve(());
            }
        });
        finished.promise().await;
        waiter.off();
        self.clock.clear_timer(&timer);
        if let (Some(signal), Some(id)) = (signal, aborts) {
            signal.off(id);
        }
    }

    // Box changes

    fn box_changed(self: &Rc<Self>, box_id: &str) {
        let summary = self.linked().and_then(|connection| connection.boxes.get(box_id));
        // A destroyed project box took its downloads' leftover staging with it.
        if summary.as_ref().is_none_or(|summary| summary.state == BoxState::Destroyed) {
            self.forget_left_staging(box_id, None);
        }
        // A machine of the owner's lent to a chat and given back is no longer the chat's either.
        let gone =
            |summary: &BoxSummary| matches!(summary.state, BoxState::Destroying | BoxState::Destroyed) || summary.purpose != BoxPurpose::Temporary;
        if summary.as_ref().is_none_or(gone) {
            self.box_gone(box_id).detach();
        }
    }

    /// A box went: its forwards close and its jobs are forgotten. Concurrent calls share one cleanup.
    fn box_gone(self: &Rc<Self>, box_id: &str) -> Promise<()> {
        let running = self.closing.borrow().get(box_id).cloned();
        if let Some(running) = running {
            return running;
        }
        let work = rt::spawn(self.clone().clean_up_box(box_id.to_owned()));
        let done: Deferred<()> = Deferred::new();
        let cleanup = done.promise();
        self.closing.borrow_mut().insert(box_id.to_owned(), cleanup.clone());
        let (tools, box_id, ended) = (self.clone(), box_id.to_owned(), cleanup.clone());
        rt::spawn(async move {
            work.await;
            // Known as closing until the code that asked for it is through, even when there was nothing to close.
            rt::promise::tick().await;
            {
                let mut closing = tools.closing.borrow_mut();
                if closing.get(&box_id).is_some_and(|current| current.ptr_eq(&ended)) {
                    closing.shift_remove(&box_id);
                }
            }
            done.resolve(());
        })
        .detach();
        cleanup
    }

    async fn clean_up_box(self: Rc<Self>, box_id: String) {
        let jobs: Vec<Rc<Job>> = self.jobs.borrow().values().filter(|job| job.box_id == box_id).cloned().collect();
        jobs.iter().for_each(|job| self.forget_job(job, "The box was destroyed."));
        let on_host = self.forwards.borrow_mut().shift_remove(&box_id).unwrap_or_default();
        let in_project_boxes = self.project_forwards.borrow_mut().shift_remove(&box_id).unwrap_or_default();
        // A forward that never opened, or one already closed: nothing to close.
        let mut closings: Vec<Promise<()>> = Vec::new();
        for forward in on_host.take().into_values() {
            closings.push(rt::spawn(async move {
                if let Ok(forward) = forward.await {
                    let _ = forward.close().await;
                }
            }));
        }
        for forward in in_project_boxes.take().into_values() {
            closings.push(rt::spawn(async move {
                if let Ok(forward) = forward.await {
                    let _ = forward.close().await;
                }
            }));
        }
        rt::promise::all_settled(closings).await;
    }

    /// Stop following a job and answer whoever waits for it; `lost` says why, unless it had ended.
    fn forget_job(&self, job: &Job, lost: &str) {
        job.detach();
        if job.running.get() {
            job.lose(lost.to_owned());
        }
        job.wake();
        self.jobs.borrow_mut().shift_remove(&job.job_id);
    }

    async fn close_everything(self: Rc<Self>) {
        let mut box_ids: IndexSet<String> = self.forwards.borrow().keys().cloned().collect();
        box_ids.extend(self.project_forwards.borrow().keys().cloned());
        let jobs = self.jobs.borrow().clone();
        box_ids.extend(jobs.values().map(|job| job.box_id.clone()));
        jobs.values().for_each(|job| self.forget_job(job, JOB_UNFOLLOWED));
        let closings: Vec<Promise<()>> = box_ids.iter().map(|box_id| self.box_gone(box_id)).collect();
        rt::promise::all_settled(closings).await;
    }

    fn destroy_quietly(self: &Rc<Self>, boxes: &Rc<dyn TemporaryBoxes>, box_id: &str, reason: BoxDestroyedReason) {
        let (tools, boxes, box_id) = (self.clone(), boxes.clone(), box_id.to_owned());
        rt::spawn(async move {
            match boxes.destroy_box(&box_id, reason).await {
                Ok(()) => tools.box_gone(&box_id).await,
                Err(error) => tools.log_error(&format!("boxes: destroying box {box_id} ({reason}) failed"), &error),
            }
        })
        .detach();
    }

    fn log_error(&self, message: &str, error: &Error) {
        if let Some(logger) = &self.deps.logger {
            logger.error(&format!("{message} {}", error_name(error)));
        }
    }

    /// A box-service error as the agent reads it: its own message for a known code, else a generic one.
    fn service_refusal(&self, error: &Error, fallback: &str) -> BoxRefusal {
        if let Some(code) = error.code()
            && let Some(status) = box_error_status(code)
        {
            let message = if str16::trim(error.message()).is_empty() { fallback.to_owned() } else { clip(error.message(), MAX_MESSAGE_CHARS) };
            return refusal(status, code, message);
        }
        self.log_error("boxes: the box service failed", error);
        refusal(500, "INTERNAL", fallback)
    }
}

// Helpers

const UPLOAD_CANCELLED: &str = "The upload was cancelled; the box may hold part of it.";
const DOWNLOAD_CANCELLED: &str = "The download was cancelled; nothing was written.";

/// `summary` with the alias and the command of `ssh`, when there is one.
fn with_ssh(summary: BoxSummary, ssh: Option<TemporaryBoxSshAlias>) -> BoxSummary {
    match ssh {
        Some(ssh) => BoxSummary { ssh_alias: Some(ssh.alias), ssh_command: Some(ssh.command), ..summary },
        None => summary,
    }
}

fn not_ready_message(summary: &BoxSummary) -> String {
    match summary.state {
        BoxState::Provisioning => "The box is still starting; wait for create_box to return.".into(),
        BoxState::Unreachable => "The box is unreachable right now (reconnecting…); try again shortly.".into(),
        BoxState::Destroying => "The box is being destroyed.".into(),
        BoxState::DestroyFailed => "Destroying the box failed; call destroy_box again.".into(),
        BoxState::Destroyed => {
            let why = summary.destroyed_reason.map_or_else(String::new, |reason| format!(" ({reason})"));
            format!("The box was destroyed{why}; create a new one if you still need one.")
        }
        state => format!("The box is {state}."),
    }
}

/// The create body, validated, or the reason it is refused.
fn parse_create_request(body: &Value) -> std::result::Result<CreateTemporaryBoxRequest, String> {
    let Value::Object(body) = body else { return Err("The body must be an object.".into()) };
    let kind = body.get("kind").and_then(BoxKind::from_value).ok_or("kind is not a box kind.")?;
    let provider = body.get("provider").and_then(BoxProviderId::from_value).ok_or("provider is not a box provider.")?;
    let text = |name: &str, max: usize| {
        let value = body.get(name).and_then(Value::as_str);
        value.filter(|value| !str16::trim(value).is_empty() && str16::len(value) <= max).map(str::to_owned)
    };
    let (Some(size), Some(region)) = (text("size", 200), text("region", 200)) else { return Err("size and region are required.".into()) };
    let image = text("image", 200);
    if body.contains_key("image") && image.is_none() {
        return Err("image must be an image id.".into());
    }
    let limits = TEMPORARY_BOX_MIN_LIFETIME_MINUTES..=TEMPORARY_BOX_MAX_LIFETIME_MINUTES;
    let lifetime = body.get("lifetimeMinutes").and_then(Value::as_f64).and_then(rt::num::safe_int).filter(|minutes| limits.contains(minutes));
    let Some(lifetime_minutes) = lifetime else {
        return Err(format!(
            "lifetimeMinutes must be a whole number from {TEMPORARY_BOX_MIN_LIFETIME_MINUTES} to {TEMPORARY_BOX_MAX_LIFETIME_MINUTES}."
        ));
    };
    let Some(purpose_note) = text("purposeNote", TEMPORARY_BOX_PURPOSE_MAX_CHARS) else {
        return Err(format!("purposeNote is required (at most {TEMPORARY_BOX_PURPOSE_MAX_CHARS} characters)."));
    };
    Ok(CreateTemporaryBoxRequest { kind, provider, size, region, image, lifetime_minutes, purpose_note })
}

/// `path` resolved (realpath, symlinks included) inside `project`, or a refusal.
async fn inside_project(project: &str, path: &str) -> Step<String> {
    if str16::trim(path).is_empty() || path.contains('\0') {
        return refuse(400, "INVALID_ARGUMENT", "local_path is not a usable path.");
    }
    assert_inside_fs_root(project, path).await.map_err(outside_project)
}

/// `path` resolved in the project box (realpath there, symlinks included) inside `root`, or a refusal.
async fn inside_box_project(project_box: &BoxProjectFs, root: &str, path: &str) -> Step<String> {
    if str16::trim(path).is_empty() || path.contains('\0') {
        return refuse(400, "INVALID_ARGUMENT", "local_path is not a usable path.");
    }
    if !path.starts_with('/') {
        return refuse(403, "PERMISSION_DENIED", OUTSIDE_PROJECT);
    }
    project_box.assert_inside(root, path).await.map_err(outside_project)
}

const OUTSIDE_PROJECT: &str = "local_path must lie inside this chat's project.";
fn outside_project(error: Error) -> Stop {
    if error.is::<FsSandboxError>() { refusal(403, "PERMISSION_DENIED", OUTSIDE_PROJECT).into() } else { error.into() }
}

/// The box path `remote_path` names, or a refusal.
fn remote_path_for(sys: &BoxSysInfo, remote_path: &str) -> BoxOutcome<String> {
    box_path_for(sys, Some(remote_path))
        .filter(|_| !str16::trim(remote_path).is_empty())
        .ok_or_else(|| refusal(400, "INVALID_ARGUMENT", "remote_path is not a usable path."))
}

/// The file or directory a download copies, or why it cannot be one.
async fn remote_item(connection: &Rc<dyn BoxConnection>, remote: &str, signal: Option<&AbortSignal>) -> BoxOutcome<BoxFsStat> {
    let params = BoxFsStatParams { path: remote.to_owned(), follow_symlinks: None };
    let found = connection.request(box_methods::FsStat, params, with_signal(signal)).await;
    let found = found.map_err(|error| transfer_failed("The box could not read remote_path", &error))?;
    let found = found.ok_or_else(|| refusal(404, "NOT_FOUND", format!("Nothing at remote_path {} in the box.", clip(remote, 200))))?;
    if !matches!(found.kind, BoxFsKind::File | BoxFsKind::Dir) {
        return refuse(400, "INVALID_ARGUMENT", "remote_path must be a file or a directory.");
    }
    Ok(found)
}

/// Which path of an unpacked tar is the downloaded directory itself. A box may pack the directory (one top entry, its own name) or
/// its contents (its entries at the top): a single top entry with the directory's name is the directory, unless the box's listing
/// says that name is its only child: then two levels of that name mean the directory itself was packed. `None` when the item is not
/// a real directory (a remote_path that is a symlink to one is packed as the symlink): nothing is followed through it, scanned or
/// moved into the project.
async fn unpacked_item(
    connection: &Rc<dyn BoxConnection>,
    remote: &str,
    staging: &str,
    signal: Option<&AbortSignal>,
    fs: &dyn GitMetadataFs,
) -> Result<Option<String>> {
    let name = box_basename(remote);
    let is_only = |names: &[GitMetadataEntry]| names.len() == 1 && names[0].name == name;
    if !is_only(&fs.list(staging).await?) {
        return Ok(Some(staging.to_owned()));
    }
    let top = path::join(&[staging, name]);
    let top_is_dir = fs.kind(&top).await? == Some(GitEntryKind::Dir);
    let listing = connection.request(box_methods::FsReaddir, BoxPathParams { path: remote.to_owned() }, with_signal(signal)).await?;
    let own_only_child = listing.len() == 1 && listing[0].name == name;
    if own_only_child {
        // A top entry that is no real directory is one of the contents, not the packed directory.
        let packed = top_is_dir && is_only(&fs.list(&top).await.unwrap_or_default());
        return Ok(Some(if packed { top } else { staging.to_owned() }));
    }
    Ok(top_is_dir.then_some(top))
}

/// Unpacks the tar stream `source` with the host's tar into the fresh, private directory `staging` (tar refuses members that climb
/// out with `..` or absolute names, and links cannot redirect writes into existing paths there).
async fn unpack_on_host(source: &Readable, counter: &ByteCounter, staging: &str) -> Result<()> {
    let stdio = [Stdio::Pipe, Stdio::Ignore, Stdio::Pipe].into();
    let tar = rt::process::spawn("tar", &["-xf", "-", "-C", staging, "--no-same-owner"], SpawnOptions { stdio, ..Default::default() })?;
    let exited = process_exit(&tar);
    let unpack_error = |ended: &TarExit| {
        let why = if ended.stderr.is_empty() { String::new() } else { format!(": {}", ended.stderr) };
        Error::new(format!("tar could not unpack the directory{why}"))
    };
    // Tar may stop at its end markers before the box finishes the stream. Keep reading and counting that tail: a later box error
    // or an oversized stream must still fail the download.
    let input = PassThrough::new();
    let input_error: Rc<RefCell<Option<Error>>> = Rc::default();
    let stdin = tar.stdin();
    let (feeding, failed) = (input.clone(), input_error.clone());
    stdin.on_error(move |error| {
        if error.code() == Some("EPIPE") {
            return;
        }
        failed.replace(Some(error.clone()));
        if !feeding.writable_finished() {
            feeding.destroy_with(error.clone());
        }
    });
    let (draining, closed) = (input.clone(), stdin.clone());
    stdin.once_close(move || {
        draining.unpipe(&closed);
        draining.resume();
    });
    input.pipe(&stdin);
    let (ending, feeding) = (exited.clone(), input.clone());
    rt::spawn(async move {
        let failure = match ending.await {
            Ok(ended) if ended.code == Some(0) => return,
            Ok(ended) => unpack_error(&ended),
            Err(error) => error,
        };
        if !feeding.writable_finished() {
            feeding.destroy_with(failure);
        }
    })
    .detach();
    if let Err(error) = pipeline(&[source, &counter.stream, &input]).await {
        tar.kill(SIGTERM);
        let _ = exited.await;
        return Err(error);
    }
    let ended = exited.await?;
    let failed = input_error.take();
    if let Some(error) = failed {
        return Err(error);
    }
    if ended.code != Some(0) {
        return Err(unpack_error(&ended));
    }
    Ok(())
}

/// A pass-through stream that counts bytes and fails once more than its maximum went through.
struct ByteCounter {
    stream: Transform,
    bytes: Rc<Cell<i64>>,
    over: Rc<Cell<bool>>,
}
impl ByteCounter {
    /// `max`: no limit when `None`.
    fn new(max: Option<i64>) -> Self {
        let (bytes, over): (Rc<Cell<i64>>, Rc<Cell<bool>>) = Default::default();
        let (count, exceeded) = (bytes.clone(), over.clone());
        let stream = Transform::new(TransformOptions::new().transform(move |_, chunk, callback| {
            count.set(count.get() + chunk.len() as i64);
            if max.is_some_and(|max| count.get() > max) {
                exceeded.set(true);
                return callback.err(Error::new("too large"));
            }
            callback.push(chunk);
        }));
        Self { stream, bytes, over }
    }
    /// What went through, to read.
    fn output(&self) -> Readable {
        self.stream.clone().into()
    }
    fn bytes(&self) -> i64 {
        self.bytes.get()
    }
    fn over(&self) -> bool {
        self.over.get()
    }
}

fn is_aborted(signal: Option<&AbortSignal>) -> bool {
    signal.is_some_and(AbortSignal::aborted)
}
fn with_signal(signal: Option<&AbortSignal>) -> BoxRequestOptions {
    BoxRequestOptions { signal: signal.cloned(), ..Default::default() }
}
/// A bounded read: the stat's size, at most one byte past the cap (so a counter trips on it).
fn bounded_read(size: i64, max: i64, signal: Option<&AbortSignal>) -> BoxReadFileOptions {
    BoxReadFileOptions { length: Some(size.min(max + 1)), signal: signal.cloned(), ..Default::default() }
}
/// The mode of a downloaded file: only whether it can be run is kept.
fn file_mode(mode: i64) -> i64 {
    if mode & 0o111 != 0 { 0o755 } else { 0o644 }
}

/// Run `f` once when `signal` aborts (now, if it already has).
fn abort_with(signal: Option<&AbortSignal>, f: impl Fn() + 'static) {
    let Some(signal) = signal else { return };
    if signal.aborted() {
        f();
    } else {
        signal.on_abort(move |_| f());
    }
}

/// How a `tar` ended: its exit code and the start of its stderr (for the message).
#[derive(Clone, Debug)]
struct TarExit {
    code: Option<i64>,
    stderr: String,
}

/// The start of a process's stderr.
fn collect_stderr(stream: &Readable) -> Rc<RefCell<Vec<u8>>> {
    let held: Rc<RefCell<Vec<u8>>> = Rc::default();
    let collected = held.clone();
    stream.on_data(move |chunk| {
        let mut held = held.borrow_mut();
        if held.len() < 4096 {
            held.extend_from_slice(chunk);
        }
    });
    collected
}
fn tar_exit(code: Option<i64>, stderr: &RefCell<Vec<u8>>) -> TarExit {
    TarExit { code, stderr: str16::trim(&buffer::to_utf8(&stderr.borrow())).to_owned() }
}

/// A child's exit code and the start of its stderr (for the message).
fn process_exit(child: &ChildProcess) -> Promise<Result<TarExit>> {
    let exited: Deferred<Result<TarExit>> = Deferred::new();
    let stderr = collect_stderr(&child.stderr());
    let (failed, closed) = (exited.clone(), exited.clone());
    child.once_error(move |error| {
        failed.reject(error.clone());
    });
    child.once_close(move |code, _| {
        closed.resolve(Ok(tar_exit(code, &stderr)));
    });
    exited.promise()
}

/// A box process's exit (a link drop ends it with SIGHUP) and the start of its stderr (for the message).
fn box_process_exit(process: &Rc<dyn BoxProcess>) -> Promise<Result<TarExit>> {
    let exited: Deferred<Result<TarExit>> = Deferred::new();
    let stderr = collect_stderr(&process.stderr());
    let (failed, ended) = (exited.clone(), exited.clone());
    process.once_error(move |error| {
        failed.reject(error.clone());
    });
    process.once_exit(move |code, _| {
        ended.resolve(Ok(tar_exit(code, &stderr)));
    });
    exited.promise()
}

/// Stream `source` through `through` into `write` (the box write consuming `through`). Settles once both ended: a box that commits
/// before the source ends still waits for it (a later source error or the byte cap fails the transfer); a failure on either side
/// destroys the other.
async fn relay(source: &Readable, through: &Transform, write: Promise<Result<()>>) -> Result<()> {
    let piped = pipeline(&[source, through]);
    if let Err(error) = rt::promise::all([write, piped]).await {
        source.destroy();
        through.destroy();
        return Err(error);
    }
    Ok(())
}

/// The project box cannot be reached: the refusal names the chat's project box, not the temporary one.
fn project_box_refusal(error: &BoxFsUnavailableError) -> BoxRefusal {
    refusal(error.status() as u16, error.code.as_str(), format!("This chat's project lives in its own box ({}). {}", error.box_id, error.message))
}
/// An error of a transfer with a box project: its box's when that is what failed.
fn box_project_failure(project_box: &BoxProjectFs, what: &str, error: &Error) -> BoxRefusal {
    if let Some(unavailable) = error.downcast_ref::<BoxFsUnavailableError>() {
        return project_box_refusal(unavailable);
    }
    if !project_box.connection.connected() {
        return project_box_refusal(&project_box.not_connected());
    }
    transfer_failed(what, error)
}

fn transfer_failed(what: &str, error: &Error) -> BoxRefusal {
    refusal(502, "BOX_TRANSFER_FAILED", format!("{what}: {}", clip(error.message(), 300)))
}
fn unread_directory(ended: &TarExit) -> BoxRefusal {
    let why = if ended.stderr.is_empty() { String::new() } else { format!(": {}", clip(&ended.stderr, 300)) };
    refusal(500, "BOX_TRANSFER_FAILED", format!("tar could not read the directory{why}."))
}
fn too_large() -> BoxRefusal {
    let limit = BOX_DOWNLOAD_MAX_BYTES / 1024_i64.pow(3);
    refusal(413, "TOO_LARGE", format!("The download is over {limit} GiB; pack or split it in the box first."))
}
fn project_itself() -> BoxRefusal {
    refusal(400, "INVALID_ARGUMENT", "local_path is the project itself: name a new file or directory inside it.")
}
fn already_exists(directory: bool) -> BoxRefusal {
    let what = if directory { " as a directory" } else { "" };
    refusal(409, "ALREADY_EXISTS", format!("local_path already exists{what}: name a new path, or remove it first."))
}
fn forward_limit() -> BoxRefusal {
    refusal(409, "FORWARD_LIMIT", format!("This box already has {MAX_FORWARDS_PER_BOX} forwarded ports."))
}
fn not_started(command: &str, error: &Error) -> BoxRefusal {
    refusal(502, "BOX_EXEC_FAILED", format!("{command} could not be started in the box: {}", clip(error.message(), 300)))
}

/// The URL of a loopback port (the host's or a box's, depending on where it is opened).
fn loopback_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/")
}

#[cfg(test)]
#[path = "tools_test.rs"]
mod tools_test;
