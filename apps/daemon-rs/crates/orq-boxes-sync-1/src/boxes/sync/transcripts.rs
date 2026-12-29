//! Port of apps/daemon/src/boxes/sync/transcripts.ts
//!
//! `BoxTranscriptSync`: provider transcripts are written in the box and mirrored to the
//! host account home at the identical paths after every turn, so the host's history readers
//! (`agent_conversations.rs`, the adapters' history code) and a later resume keep working; before
//! a resume in a box, the session's files go into the box first.
//!
//! What a session's files are, per CLI (paths relative to the config root the CLI ran with):
//!
//! - Claude: `projects/<encoded cwd>/<session>.jsonl` plus the `<session>/` sidecar dir
//!   (`subagents/*.jsonl`, `tool-results/*`). The encoding is the CLI's: every character outside
//!   `[A-Za-z0-9]` becomes `-`, and names longer than 200 characters end in a hash (matched by
//!   prefix, as `agent_conversations.rs` does).
//! - Codex: `sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`. Its SQLite state DB is never
//!   copied: Codex rebuilds it from the rollouts in the box's `CODEX_HOME` on its own (the
//!   agent-host's Codex launcher decides when to seed it, as `agent_isolation/codex_seed.rs` does on
//!   the host).
//! - Grok: `sessions/<encodeURIComponent(cwd)>/<session id>/` (`summary.json`, `updates.jsonl`, …).
//! - OpenCode: its sessions live in a SQLite DB (`opencode.db`), not in files, so the session goes
//!   through `opencode export <id>` on one side and `opencode import <file>` on the other. Import
//!   keeps the session id, adds the messages and parts it does not have yet (checked on 1.18.34)
//!   and leaves an existing session row as it is, so a mirrored session's title and time are those
//!   of its first import. Import takes the session's directory from its cwd, so it runs in `cwd`.
//!
//! **Box paths.** A box spells the cwd as `host_to_box_path(cwd)` (Windows: `C:\orq\…`) and may record
//! its realpath instead (macOS: `/var` → `/private/var`), so the encoded folder of each spelling is
//! read and mapped to the host's own encoding of `cwd`; a resume pushes into each spelling. A name
//! over 200 characters keeps the hash of the side it comes from: it cannot be computed here, and
//! the readers match only the prefix. A pull from a box name too short to have one goes to the host
//! folder that holds the session already, and to a computed suffix only when none does.
//!
//! **The box is untrusted.** Every name a box lists must be one plain path segment (`walk_box` drops
//! the rest), a session id must be one too, and a host write lands only below the session dir's
//! realpath without following any link under it (`host_target_below`; appends open with
//! `O_NOFOLLOW`), never in the daemon's deny roots, and never on a temp file of either side.
//!
//! **Transfer.** `*.jsonl` files are append-only: when the host copy is a prefix of the box's
//! (checked with a hash of that prefix computed in the box), only the new tail travels; a file
//! whose earlier bytes changed, and every other file, travels whole (streamed to a temp file +
//! rename on the host); a `*.jsonl` shorter than the host's is skipped with a warning. Unchanged
//! files (box and host copies as last mirrored) cost a stat per side. Operations on one box run
//! one at a time, so overlapping pulls never interleave.
//!
//! **Resume.** A resume never overwrites a box copy that is ahead of the host (a turn that ran on
//! after its pull was lost: the leftover CLI is stopped first by the agent host): a box `*.jsonl`
//! whose first host-size bytes are the host copy has its tail mirrored to the host instead; a box
//! copy that changed since its last sync in any other way has diverged and is kept (warned). A
//! copy the box did not change since its last sync is replaced by the host's.
//!
//! **Relocated sessions (Claude).** When a session's cwd moves into another project folder (an
//! `EnterWorktree` into `<cwd>/.claude/worktrees/<name>`), the CLI MOVES the transcript and its
//! sidecar into that folder and writes on there; `--resume` from the cwd still finds it there
//! (its recorded cwd is below the cwd): unless a copy sits in the cwd's own folder, which
//! shadows it. So the folders of paths below the cwd that hold the session (`<cwd folder>-…`,
//! paired by suffix) are mirrored too; after a pull, a host copy in a folder the box no longer
//! holds the transcript in is deleted when it is where the box's live copy began (the host
//! mirrors the move), and kept with a warning otherwise; and a resume pushes only into the
//! folders where the box holds the transcript: a box without one gets the host's newest copy,
//! where the CLI last wrote it: never a stale copy beside the live one.
//!
//! **One history per box.** The host's account homes all link their history dir (Claude `projects`,
//! Codex and Grok `sessions`) to one shared dir, so a chat moving between accounts keeps one
//! transcript. A POSIX box with identity paths gets the same link at every CLI start. A real dir an
//! earlier sync left in an account home is merged into the shared one first, the longest `*.jsonl`
//! (the newest other file) winning per file, and what lost stays in `<entry>.pre-share`. Files of a
//! running CLI must not move, so a box running another CLI of that agent is merged at a later start.
//! Until then, and on boxes without links, a home can hold a copy older than the chat: a resume
//! replaces a shorter copy that is no prefix of the host's, and a pull never shortens a host
//! transcript, so an account's old copy can neither be resumed nor overwrite the conversation.
use super::box_fs::{
    BoxHashItem, BoxHasher, BoxProcessResult, RunBoxProcessOptions, box_path_of, box_stat, exec_box_hasher, run_box_process, walk_box, write_box_file,
};
use super::host_fs::{HostWriteOptions, HostWriteSource, HostWritten, host_target_below, or_absent, sha256_file, write_host_stream_atomic};
use super::rules::{default_sync_deny_roots, is_denied_real_path, is_safe_entry_name, is_safe_rel_path, is_temp_name};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxAgentEnsurePathsParams, BoxFsKind, BoxFsRenameParams, BoxFsRmParams, BoxFsStat, BoxFsStatParams, BoxFsSymlinkParams, BoxNoParams, BoxOs, BoxPathMap,
    BoxPathParams, box_methods, host_to_box_path,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxHub, BoxReadFileOptions, BoxRequestOptions, BoxSyncAgent, BoxTranscriptRequest as TranscriptRequest,
    BoxTranscriptSync, BoxWriteFileOptions,
};
use orq_root_1::keyed_queue::KeyedQueue;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fs::{ReadStreamOptions, RmOptions, WriteFileOptions, constants, create_read_stream};
use rt::process::{SpawnOptions, Stdio, spawn};
use rt::stream::Bytes;
use rt::{Deferred, Error, LocalBoxFuture, Result, path};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// A host process that ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostRunResult {
    pub code: Option<i64>,
    pub stdout: Bytes,
    pub stderr: String,
}

/// Options of a [`HostRunner`].
#[derive(Clone, Default)]
pub struct HostRunOptions {
    pub cwd: String,
    pub timeout_ms: i64,
    pub signal: Option<AbortSignal>,
}

/// `(command, args, options)`: runs a host process to completion.
pub type HostRunner = Rc<dyn Fn(String, Vec<String>, HostRunOptions) -> LocalBoxFuture<'static, Result<HostRunResult>>>;

/// How the two `opencode` CLIs are run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpencodeSyncOptions {
    /// The host's `opencode` executable (the registry's resolved binary). Default `opencode`.
    pub host_command: Option<String>,
    /// The box's `opencode`. Default `opencode` (on the box PATH).
    pub box_command: Option<String>,
}

/// What a [`BoxTranscriptSyncService`] is made with.
#[derive(Clone)]
pub struct BoxTranscriptSyncOptions {
    /// The daemon's appdir: its secret places (`default_sync_deny_roots`) are never written.
    pub appdir: String,
    /// Realpath roots never written (replaces the appdir's defaults).
    pub deny_roots: Option<Vec<String>>,
    /// Only `get` is used.
    pub hub: Rc<dyn BoxHub>,
    /// Default [`exec_box_hasher`].
    pub hasher: Option<BoxHasher>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
    pub opencode: Option<OpencodeSyncOptions>,
    /// Runs host processes (tests replace it).
    pub run_host: Option<HostRunner>,
}
impl BoxTranscriptSyncOptions {
    /// The required ones; everything else at its default.
    pub fn new(appdir: impl Into<String>, hub: Rc<dyn BoxHub>) -> Self {
        Self { appdir: appdir.into(), deny_roots: None, hub, hasher: None, logger: None, opencode: None, run_host: None }
    }
}

/// Claude's name for a cwd's transcript dir (the SDK's `sanitizePath`): every UTF-16 unit outside `[a-zA-Z0-9]` is a `-`.
pub fn claude_project_dir_name(cwd: &str) -> String {
    let mut name = String::with_capacity(cwd.len());
    for c in cwd.chars() {
        if c.is_ascii_alphanumeric() { name.push(c) } else { name.extend(std::iter::repeat_n('-', c.len_utf16())) }
    }
    name
}

const CLAUDE_DIR_NAME_MAX: usize = 200;

/// The folder standing for `folder` on the other side, where the cwd encodes to `encoded`. A name over the limit takes `folder`'s hash; when
/// that has none, any suffix will do (see "Box paths").
fn claude_folder_for(encoded: &str, folder: &str) -> String {
    if encoded.len() <= CLAUDE_DIR_NAME_MAX {
        return encoded.to_owned();
    }
    let suffix = match folder.get(CLAUDE_DIR_NAME_MAX + 1..) {
        Some(hash) => hash.to_owned(),
        None => rt::crypto::sha256_hex(encoded)[..8].to_owned(),
    };
    format!("{}-{suffix}", &encoded[..CLAUDE_DIR_NAME_MAX])
}

const OPENCODE_TIMEOUT_MS: i64 = 120_000;

/// The dir of a config root that every account home shares on the host.
fn history_dir(agent: BoxSyncAgent) -> Option<&'static str> {
    match agent {
        BoxSyncAgent::Claude => Some("projects"),
        BoxSyncAgent::Codex | BoxSyncAgent::Grok => Some("sessions"),
        BoxSyncAgent::Opencode => None,
    }
}

type Connection = Rc<dyn BoxConnection>;

/// One host dir and the box dir standing for it.
#[derive(Clone)]
struct DirPair {
    host: String,
    /// A HOST-shaped path whose `host_to_box_path` is the box dir (so box helpers can map it).
    r#box: String,
}

struct FileToMirror {
    /// Host-shaped path of the box file (see [`DirPair::box`]).
    r#box: String,
    /// The host session dir it mirrors into, and its path below it (plain names only).
    base: String,
    rel: String,
    size: i64,
    mtime_ms: f64,
}

/// One box copy of a Claude session's transcript.
struct SessionCopy<'a> {
    pair: &'a DirPair,
    r#box: String,
    info: BoxFsStat,
}

/// Both sides of a file as they were when it was last mirrored or pushed.
#[derive(Clone, Copy)]
struct Mirrored {
    size: i64,
    mtime_ms: f64,
    host_size: i64,
    host_mtime_ms: f64,
}

const OPEN_EXISTING_NOFOLLOW: i64 = constants::O_RDWR | constants::O_NOFOLLOW;

/// The default [`HostRunner`]: a child process with the daemon's environment and no stdin.
fn default_run_host(command: String, args: Vec<String>, options: HostRunOptions) -> LocalBoxFuture<'static, Result<HostRunResult>> {
    Box::pin(async move {
        let child = spawn(
            &command,
            &args,
            SpawnOptions {
                cwd: Some(options.cwd),
                env: Some(rt::env::all()),
                stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(),
                signal: options.signal,
                timeout: options.timeout_ms,
                ..Default::default()
            },
        )?;
        let out: Rc<RefCell<Vec<u8>>> = Rc::default();
        let err: Rc<RefCell<Vec<u8>>> = Rc::default();
        let sink = out.clone();
        child.stdout().on_data(move |chunk| sink.borrow_mut().extend_from_slice(chunk));
        let sink = err.clone();
        child.stderr().on_data(move |chunk| sink.borrow_mut().extend_from_slice(chunk));
        let ended: Deferred<Result<Option<i64>>> = Deferred::new();
        let failed = ended.clone();
        child.once_error(move |error| {
            failed.reject(error.clone());
        });
        let closed = ended.clone();
        child.once_close(move |code, _| {
            closed.resolve(Ok(code));
        });
        let code = ended.promise().await?;
        Ok(HostRunResult { code, stdout: out.take().into(), stderr: rt::buffer::into_utf8(err.take()) })
    })
}

/// SHA-256 of a host file's first `length` bytes.
async fn sha256_file_prefix(path: &str, length: i64) -> Result<String> {
    let mut hash = rt::crypto::sha256();
    if length > 0 {
        let stream = create_read_stream(path, ReadStreamOptions { start: Some(0), end: Some(length - 1), ..Default::default() });
        let mut chunks = stream.iter();
        while let Some(chunk) = chunks.next().await {
            hash.push(chunk?);
        }
    }
    Ok(hash.digest_hex())
}

/// A session id becomes a path segment and a process argument: one plain name, no option look.
fn check_session_ref(request: &TranscriptRequest) -> Result<()> {
    match &request.session_ref {
        Some(id) if !is_safe_entry_name(id) || id.starts_with('-') => {
            Err(Error::new("Refusing a transcript sync for an invalid session id.").with_code("BOX_INVALID_REQUEST"))
        }
        _ => Ok(()),
    }
}

/// An exit code as a template string shows it.
fn exit_text(code: Option<i64>) -> String {
    code.map_or_else(|| "null".to_owned(), |code| code.to_string())
}

/// The first segment of a relative path.
fn top_of(rel: &str) -> &str {
    rel.split('/').next().unwrap_or_default()
}

fn aborting(signal: &AbortSignal) -> BoxRequestOptions {
    BoxRequestOptions { signal: Some(signal.clone()), ..Default::default() }
}

/// `posix.normalize(root).replace(/\/+$/, "")`.
fn config_root_of(request: &TranscriptRequest) -> String {
    path::normalize(&request.config_root).trim_end_matches('/').to_owned()
}

/// The transcript sync of every box (module doc). Its methods are [`BoxTranscriptSync`]'s.
pub struct BoxTranscriptSyncService {
    options: BoxTranscriptSyncOptions,
    /// Queued operations hold the service through this.
    this: Weak<Self>,
    hasher: BoxHasher,
    run_host: HostRunner,
    deny_roots: Vec<String>,
    /// `<boxId>|<box file>` → both copies when the file was last mirrored or pushed.
    mirrored: RefCell<IndexMap<String, Mirrored>>,
    /// One operation at a time per box.
    queue: KeyedQueue,
}
impl BoxTranscriptSyncService {
    /// Starts nothing.
    pub fn new(options: BoxTranscriptSyncOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            hasher: options.hasher.clone().unwrap_or_else(|| Rc::new(exec_box_hasher)),
            run_host: options.run_host.clone().unwrap_or_else(|| Rc::new(default_run_host)),
            deny_roots: options.deny_roots.clone().unwrap_or_else(|| default_sync_deny_roots(&options.appdir)),
            mirrored: RefCell::default(),
            queue: KeyedQueue::default(),
            options,
        })
    }
    /// The service itself, for what outlives the call.
    fn me(&self) -> Rc<Self> {
        self.this.upgrade().expect("the service is held by its caller")
    }

    // One history per box

    /// Make the box's history dir of this config root the link the host's is (see the module doc).
    async fn share_box_history(&self, connection: &Connection, request: &TranscriptRequest, signal: &AbortSignal) -> Result<()> {
        let Some(entry) = history_dir(request.agent) else { return Ok(()) };
        if connection.paths() != BoxPathMap::Identity || connection.sys().os == BoxOs::Win32 {
            return Ok(());
        }
        let on_box = |host_path: &str| box_path_of(&**connection, host_path);
        let link = format!("{}/{entry}", config_root_of(request));
        let Ok(target) = rt::fs::readlink(&link).await else { return Ok(()) };
        if !path::is_absolute(&target) || path::basename(&target) != entry || is_denied_real_path(&target, &self.deny_roots) {
            return Ok(());
        }
        let params = BoxFsStatParams { path: on_box(&link)?, follow_symlinks: Some(false) };
        let info = connection.request(box_methods::FsStat, params, aborting(signal)).await?;
        let is_dir = match info.map(|info| info.kind) {
            None => false,
            Some(BoxFsKind::Dir) => true,
            Some(_) => return Ok(()), // the link is there, or something that is no dir
        };
        let aside = format!("{link}.pre-share");
        let share = async || -> Result<()> {
            if is_dir {
                let procs = connection.request(box_methods::ProcList, BoxNoParams {}, aborting(signal)).await?;
                let prefix = format!("agent-{}-", request.agent);
                if procs.iter().any(|proc| proc.running && proc.proc_id.starts_with(&prefix)) {
                    return Ok(());
                }
            }
            let params = BoxAgentEnsurePathsParams { paths: vec![on_box(&target)?] };
            connection.request(box_methods::AgentEnsurePaths, params, aborting(signal)).await?;
            if is_dir {
                self.merge_box_dir(connection, &link, &target, signal).await?;
                self.box_rename(connection, &link, &aside, signal).await?;
            }
            let params = BoxFsSymlinkParams { target: on_box(&target)?, path: on_box(&link)? };
            connection.request(box_methods::FsSymlink, params, aborting(signal)).await
        };
        if let Err(error) = share().await {
            if !connection.connected() || signal.aborted() {
                return Err(error);
            }
            if is_dir && box_stat(&**connection, &link, Some(signal)).await?.is_none() {
                let _ = self.box_rename(connection, &aside, &link, signal).await;
            }
            self.warn(connection, &format!("{link} stays per account in the box: {}", error.message()));
        }
        Ok(())
    }

    /// `fs.rename` between two host-shaped paths.
    async fn box_rename(&self, connection: &Connection, from: &str, to: &str, signal: &AbortSignal) -> Result<()> {
        let params = BoxFsRenameParams { from: box_path_of(&**connection, from)?, to: box_path_of(&**connection, to)?, ..Default::default() };
        connection.request(box_methods::FsRename, params, aborting(signal)).await
    }

    /// Move what `from` holds into `to`; a file that loses to the one already there stays in `from`.
    async fn merge_box_dir(&self, connection: &Connection, from: &str, to: &str, signal: &AbortSignal) -> Result<()> {
        let params = BoxPathParams { path: box_path_of(&**connection, from)? };
        for entry in connection.request(box_methods::FsReaddir, params, aborting(signal)).await? {
            if !is_safe_entry_name(&entry.name) || is_temp_name(&entry.name) {
                continue;
            }
            let source = format!("{from}/{}", entry.name);
            let target = format!("{to}/{}", entry.name);
            let Some(there) = box_stat(&**connection, &target, Some(signal)).await? else {
                self.box_rename(connection, &source, &target, signal).await?;
                continue;
            };
            if there.kind == BoxFsKind::Dir && entry.kind == BoxFsKind::Dir {
                Box::pin(self.merge_box_dir(connection, &source, &target, signal)).await?;
                continue;
            }
            let here = box_stat(&**connection, &source, Some(signal)).await?;
            let Some(here) = here.filter(|here| here.kind == BoxFsKind::File && there.kind == BoxFsKind::File) else { continue };
            if if entry.name.ends_with(".jsonl") { here.size <= there.size } else { here.mtime_ms <= there.mtime_ms } {
                continue;
            }
            // The two swap, so the copy that lost is the one left behind in `from`.
            let swap = format!("{source}.swap");
            self.box_rename(connection, &target, &swap, signal).await?;
            self.box_rename(connection, &source, &target, signal).await?;
            self.box_rename(connection, &swap, &source, signal).await?;
        }
        Ok(())
    }

    // Layout

    fn connection(&self, box_id: &str) -> Result<Connection> {
        let connection = self.options.hub.get(box_id).filter(|connection| connection.connected());
        connection.ok_or_else(|| Error::new("The box is not connected.").with_code("BOX_NOT_READY"))
    }

    /// The cwd as the box may spell it: its mapped path, and its realpath in the box when different.
    async fn box_cwds(&self, connection: &Connection, cwd: &str, signal: &AbortSignal) -> Result<Vec<String>> {
        let mapped = host_to_box_path(&connection.paths(), cwd)?;
        let real = connection.request(box_methods::FsRealpath, BoxPathParams { path: mapped.clone() }, aborting(signal)).await;
        Ok(match real {
            Ok(real) if real != mapped => vec![mapped, real],
            _ => vec![mapped],
        })
    }

    async fn dir_pairs(&self, connection: &Connection, request: &TranscriptRequest, signal: &AbortSignal, for_push: bool) -> Result<Vec<DirPair>> {
        let root = config_root_of(request);
        let spellings = self.box_cwds(connection, &request.cwd, signal).await?;
        if request.agent == BoxSyncAgent::Claude {
            let projects = format!("{root}/projects");
            let host_name = claude_project_dir_name(&request.cwd);
            let mut pairs = Vec::new();
            let mut add = |host: &str, in_box: &str| pairs.push(DirPair { host: format!("{projects}/{host}"), r#box: format!("{projects}/{in_box}") });
            let host_names = if host_name.len() <= CLAUDE_DIR_NAME_MAX {
                vec![host_name.clone()]
            } else if for_push {
                self.prefix_matches(&projects, &host_name).await
            } else {
                Vec::new()
            };
            for spelling in &spellings {
                let box_name = claude_project_dir_name(spelling);
                if for_push {
                    // A short host name does not tell which folder the box uses for a long one.
                    if box_name.len() <= CLAUDE_DIR_NAME_MAX || host_name.len() > CLAUDE_DIR_NAME_MAX {
                        host_names.iter().for_each(|name| add(name, &claude_folder_for(&box_name, name)));
                    }
                } else if box_name.len() <= CLAUDE_DIR_NAME_MAX {
                    let holding = self.host_folder_holding(&projects, &host_name, request.session_ref.as_deref()).await?;
                    add(&holding.unwrap_or_else(|| claude_folder_for(&host_name, &box_name)), &box_name);
                } else {
                    for name in self.box_prefix_matches(connection, &projects, &box_name, signal).await? {
                        add(&claude_folder_for(&host_name, &name), &name);
                    }
                }
            }
            if let Some(session_ref) = &request.session_ref {
                pairs.extend(self.relocated_pairs(connection, &projects, &host_name, &spellings, session_ref, signal).await?);
            }
            return Ok(pairs);
        }
        let sessions = format!("{root}/sessions");
        if request.agent == BoxSyncAgent::Codex {
            return Ok(vec![DirPair { host: sessions.clone(), r#box: sessions }]);
        }
        // grok
        let host = format!("{sessions}/{}", rt::uri::encode_uri_component(&request.cwd));
        let pair = |spelling: &String| DirPair { host: host.clone(), r#box: format!("{sessions}/{}", rt::uri::encode_uri_component(spelling)) };
        Ok(spellings.iter().map(pair).collect())
    }

    /// Claude folders of paths below the cwd (`<cwd folder>-<suffix>`, e.g. a worktree's under `.claude/worktrees/`) holding the session on
    /// either side, paired by suffix: the CLI moves a session into the folder of its new cwd (see "Relocated sessions" in the module doc). The
    /// encoding makes `/w/proj-x` read as a path below `/w/proj` too, so only a folder holding the session's own files is taken. A cwd folder
    /// name over 200 characters ends in a hash of the whole path, so nothing below it shares a prefix with it: such a cwd has no related
    /// folders. A related name that is itself truncated hashes its whole path, so it pairs only between identical spellings.
    async fn relocated_pairs(
        &self,
        connection: &Connection,
        projects: &str,
        host_name: &str,
        spellings: &[String],
        session_ref: &str,
        signal: &AbortSignal,
    ) -> Result<Vec<DirPair>> {
        if host_name.len() > CLAUDE_DIR_NAME_MAX {
            return Ok(Vec::new());
        }
        let host_entries = rt::fs::readdir_types(projects).await.unwrap_or_default();
        let params = BoxPathParams { path: box_path_of(&**connection, projects)? };
        let box_entries = connection.request(box_methods::FsReaddir, params, aborting(signal)).await.unwrap_or_default();
        // `name` starts with `from`.
        let rename = |name: &str, from: &str, to: &str| -> Option<String> {
            if rt::str16::len(name) > CLAUDE_DIR_NAME_MAX {
                return (from == to).then(|| name.to_owned());
            }
            let renamed = format!("{to}{}", name.get(from.len()..).unwrap_or_default());
            (rt::str16::len(&renamed) <= CLAUDE_DIR_NAME_MAX && is_safe_entry_name(&renamed)).then_some(renamed)
        };
        // By box folder name.
        let mut candidates: IndexMap<String, DirPair> = IndexMap::new();
        let mut add = |host: &str, box_name: &str| {
            let pair = || DirPair { host: format!("{projects}/{host}"), r#box: format!("{projects}/{box_name}") };
            candidates.entry(box_name.to_owned()).or_insert_with(pair);
        };
        for spelling in spellings {
            let box_name = claude_project_dir_name(spelling);
            if box_name.len() > CLAUDE_DIR_NAME_MAX {
                continue;
            }
            for entry in &box_entries {
                if entry.kind != BoxFsKind::Dir || !is_safe_entry_name(&entry.name) || !entry.name.starts_with(&format!("{box_name}-")) {
                    continue;
                }
                if let Some(host) = rename(&entry.name, &box_name, host_name) {
                    add(&host, &entry.name);
                }
            }
            for entry in &host_entries {
                if !entry.is_directory() || !entry.name.starts_with(&format!("{host_name}-")) {
                    continue;
                }
                if let Some(in_box) = rename(&entry.name, host_name, &box_name) {
                    add(&entry.name, &in_box);
                }
            }
        }
        let mut pairs = Vec::new();
        for pair in candidates.into_values() {
            let held = box_stat(&**connection, &format!("{}/{session_ref}.jsonl", pair.r#box), Some(signal)).await?.is_some()
                || box_stat(&**connection, &format!("{}/{session_ref}", pair.r#box), Some(signal)).await?.is_some()
                || or_absent(rt::fs::lstat(&format!("{}/{session_ref}.jsonl", pair.host)).await)?.is_some()
                || or_absent(rt::fs::lstat(&format!("{}/{session_ref}", pair.host)).await)?.is_some();
            if held {
                pairs.push(pair);
            }
        }
        Ok(pairs)
    }

    /// Every pair's box copy of the Claude session's transcript that exists, as the box stats it.
    async fn box_session_copies<'a>(
        &self,
        connection: &Connection,
        pairs: &'a [DirPair],
        session_ref: &str,
        signal: &AbortSignal,
    ) -> Result<Vec<SessionCopy<'a>>> {
        let mut copies = Vec::new();
        for pair in pairs {
            let in_box = format!("{}/{session_ref}.jsonl", pair.r#box);
            if let Some(info) = box_stat(&**connection, &in_box, Some(signal)).await?.filter(|info| info.kind == BoxFsKind::File) {
                copies.push(SessionCopy { pair, r#box: in_box, info });
            }
        }
        Ok(copies)
    }

    /// After a pull: a host copy of the transcript in a folder where the box no longer has one was moved away by the CLI (relocated). When it is
    /// where the box's live copy (the newest) began, the host mirrors the move and deletes it, so no reader or resume takes it for the session;
    /// anything else is kept and warned about.
    async fn drop_moved_host_copies(&self, connection: &Connection, pairs: &[DirPair], session_ref: &str, signal: &AbortSignal) -> Result<()> {
        let copies = self.box_session_copies(connection, pairs, session_ref, signal).await?;
        let Some(live) = copies.iter().reduce(|newest, copy| if copy.info.mtime_ms > newest.info.mtime_ms { copy } else { newest }) else {
            return Ok(());
        };
        let hosts: IndexSet<&str> = pairs.iter().map(|pair| pair.host.as_str()).collect();
        for host in hosts {
            if copies.iter().any(|copy| copy.pair.host == host) {
                continue;
            }
            let path = format!("{host}/{session_ref}.jsonl");
            if is_denied_real_path(&path, &self.deny_roots) {
                continue;
            }
            let Some(local) = or_absent(rt::fs::lstat(&path).await)?.filter(|local| local.is_file()) else { continue };
            if live.info.size >= local.size {
                let items = vec![BoxHashItem { path: live.r#box.clone(), length: Some(local.size) }];
                let hashes = (self.hasher)(connection.clone(), items, Some(signal.clone())).await?;
                let box_hash = hashes.into_iter().next().flatten();
                if box_hash == Some(sha256_file_prefix(&path, local.size).await?) {
                    rt::fs::rm(&path, RmOptions::FORCE).await?;
                    continue;
                }
            }
            self.warn(connection, &format!("{path} is not where the box's relocated copy of the session began; the host keeps it"));
        }
        Ok(())
    }

    /// Before a Claude resume: the host folders whose files go into the box, `None` for all. Where the box holds the transcript, only there (a
    /// copy beside it would shadow it: the CLI resumes the cwd folder's first); a box without one gets the host's newest copy, which is where
    /// the CLI last wrote it.
    async fn claude_resume_hosts(&self, connection: &Connection, pairs: &[DirPair], session_ref: &str, signal: &AbortSignal) -> Result<Option<IndexSet<String>>> {
        let copies = self.box_session_copies(connection, pairs, session_ref, signal).await?;
        if !copies.is_empty() {
            return Ok(Some(copies.iter().map(|copy| copy.pair.host.clone()).collect()));
        }
        let mut newest: Option<(&str, f64)> = None;
        let hosts: IndexSet<&str> = pairs.iter().map(|pair| pair.host.as_str()).collect();
        for host in hosts {
            let local = or_absent(rt::fs::stat(&format!("{host}/{session_ref}.jsonl")).await)?;
            if let Some(local) = local.filter(|local| local.is_file())
                && newest.is_none_or(|(_, mtime_ms)| local.mtime_ms() > mtime_ms)
            {
                newest = Some((host, local.mtime_ms()));
            }
        }
        Ok(newest.map(|(host, _)| IndexSet::from([host.to_owned()])))
    }

    async fn prefix_matches(&self, dir: &str, name: &str) -> Vec<String> {
        let prefix = format!("{}-", &name[..CLAUDE_DIR_NAME_MAX]);
        let entries = rt::fs::readdir(dir).await.unwrap_or_default();
        entries.into_iter().filter(|entry| entry.starts_with(&prefix)).collect()
    }

    /// For a cwd name over the limit: the host folder with that prefix holding the session, the newest transcript's when several do.
    async fn host_folder_holding(&self, projects: &str, host_name: &str, session_ref: Option<&str>) -> Result<Option<String>> {
        let Some(session_ref) = session_ref.filter(|_| host_name.len() > CLAUDE_DIR_NAME_MAX) else { return Ok(None) };
        let mut newest: Option<(String, f64)> = None;
        for name in self.prefix_matches(projects, host_name).await {
            let local = or_absent(rt::fs::lstat(&format!("{projects}/{name}/{session_ref}.jsonl")).await)?;
            let Some(local) = local.filter(|local| local.is_file()) else { continue };
            if newest.as_ref().is_none_or(|(_, mtime_ms)| local.mtime_ms() > *mtime_ms) {
                newest = Some((name, local.mtime_ms()));
            }
        }
        Ok(newest.map(|(name, _)| name))
    }

    async fn box_prefix_matches(&self, connection: &Connection, dir: &str, name: &str, signal: &AbortSignal) -> Result<Vec<String>> {
        let prefix = format!("{}-", &name[..CLAUDE_DIR_NAME_MAX]);
        let params = BoxPathParams { path: box_path_of(&**connection, dir)? };
        let entries = connection.request(box_methods::FsReaddir, params, aborting(signal)).await.unwrap_or_default();
        let matching = entries.into_iter().filter(|entry| entry.kind == BoxFsKind::Dir && is_safe_entry_name(&entry.name) && entry.name.starts_with(&prefix));
        Ok(matching.map(|entry| entry.name).collect())
    }

    /// Whether a path below a session dir belongs to the request's session.
    fn in_session(request: &TranscriptRequest, base: &str, path: &str, is_dir: bool) -> bool {
        if path == base {
            return true;
        }
        let Some(rel) = path.strip_prefix(base).and_then(|rest| rest.strip_prefix('/')).filter(|rel| !rel.is_empty()) else { return false };
        let first = top_of(rel);
        let Some(id) = &request.session_ref else { return true };
        match request.agent {
            BoxSyncAgent::Claude => first == id || first.strip_suffix(".jsonl") == Some(id),
            BoxSyncAgent::Codex => {
                // YYYY/MM/DD/rollout-<time>-<id>.jsonl: the date dirs are entered, files must name the thread.
                let name = path::basename(rel);
                if is_dir {
                    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit())
                } else {
                    name.starts_with("rollout-") && name.ends_with(&format!("-{id}.jsonl"))
                }
            }
            BoxSyncAgent::Grok => first == id,
            BoxSyncAgent::Opencode => false,
        }
    }

    /// The session's files under a host dir, relative to it (credential files, by name or realpath, never).
    async fn host_session_files(&self, request: &TranscriptRequest, dir: &str) -> Vec<String> {
        let mut out = Vec::new();
        self.walk_host_session(request, dir, dir, "", 0, &mut out).await;
        rt::sort::sort(&mut out);
        out
    }
    fn walk_host_session<'a>(
        &'a self,
        request: &'a TranscriptRequest,
        dir: &'a str,
        path: &'a str,
        rel: &'a str,
        depth: usize,
        out: &'a mut Vec<String>,
    ) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            if depth > 8 {
                return;
            }
            for entry in rt::fs::readdir_types(path).await.unwrap_or_default() {
                let child_rel = if rel.is_empty() { entry.name.clone() } else { format!("{rel}/{}", entry.name) };
                let child = format!("{path}/{}", entry.name);
                if is_denied_real_path(&child, &self.deny_roots) || is_temp_name(&entry.name) {
                    continue;
                }
                // Names first: a big sessions tree costs a stat only for what may belong to the session.
                let (as_dir, as_file) = (Self::in_session(request, dir, &child, true), Self::in_session(request, dir, &child, false));
                if !as_dir && !as_file {
                    continue;
                }
                let Ok(info) = rt::fs::stat(&child).await else { continue };
                if info.is_directory() && as_dir {
                    self.walk_host_session(request, dir, &child, &child_rel, depth + 1, out).await;
                } else if info.is_file()
                    && as_file
                    && let Ok(real) = rt::fs::realpath(&child).await
                    && !is_denied_real_path(&real, &self.deny_roots)
                {
                    out.push(child_rel);
                }
            }
        })
    }

    // Mirroring files

    fn warn(&self, connection: &Connection, message: &str) {
        if let Some(logger) = &self.options.logger {
            logger.warn(&format!("transcript sync ({}): {message}", connection.box_id()));
        }
    }

    /// Whether neither copy changed since the file was last mirrored or pushed.
    async fn unchanged_since_mirrored(&self, box_id: &str, box_path: &str, size: i64, mtime_ms: f64, host: &str) -> bool {
        let seen = self.mirrored.borrow().get(&format!("{box_id}|{box_path}")).copied();
        let Some(seen) = seen.filter(|seen| seen.size == size && seen.mtime_ms == mtime_ms) else { return false };
        rt::fs::lstat(host).await.is_ok_and(|local| local.size == seen.host_size && local.mtime_ms() == seen.host_mtime_ms)
    }

    /// Remember both copies (the host one at `host`) as they are now.
    async fn remember(&self, box_id: &str, box_path: &str, size: i64, mtime_ms: f64, host: &str) {
        let Ok(local) = rt::fs::stat(host).await else { return };
        let seen = Mirrored { size, mtime_ms, host_size: local.size, host_mtime_ms: local.mtime_ms() };
        self.mirrored.borrow_mut().insert(format!("{box_id}|{box_path}"), seen);
    }

    async fn mirror_to_host(&self, connection: &Connection, files: &[FileToMirror], signal: &AbortSignal) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        #[derive(Clone, Copy, PartialEq)]
        enum Check {
            /// The first bytes, as many as the host has.
            Prefix(i64),
            Whole,
        }
        struct Plan<'a> {
            file: &'a FileToMirror,
            target: String,
            check: Option<Check>,
            box_hash: Option<String>,
        }
        // Where each file lands (refused ones are skipped), then one box hash batch: the prefix (append-only, grown) or the whole file (same
        // size).
        let mut plans: Vec<Plan<'_>> = Vec::new();
        for file in files {
            let target = match host_target_below(&file.base, &file.rel).await {
                Ok(target) => target,
                Err(error) if signal.aborted() => return Err(error),
                Err(error) => {
                    self.warn(connection, &format!("not mirroring {}/{}: {}", file.base, file.rel, error.message()));
                    continue;
                }
            };
            if is_denied_real_path(&target, &self.deny_roots) {
                continue;
            }
            let host_size = or_absent(rt::fs::lstat(&target).await)?.filter(|local| local.is_file()).map(|local| local.size);
            let append_only = file.rel.ends_with(".jsonl");
            let check = match host_size {
                Some(host_size) if append_only && file.size < host_size => {
                    self.warn(connection, &format!("not mirroring {target}: the box's copy is shorter than the host's"));
                    continue;
                }
                Some(host_size) if append_only && file.size > host_size => Some(Check::Prefix(host_size)),
                Some(host_size) if file.size == host_size => Some(Check::Whole),
                _ => None,
            };
            plans.push(Plan { file, target, check, box_hash: None });
        }
        let item = |plan: &Plan<'_>| {
            plan.check.map(|check| BoxHashItem { path: plan.file.r#box.clone(), length: if let Check::Prefix(length) = check { Some(length) } else { None } })
        };
        let items: Vec<BoxHashItem> = plans.iter().filter_map(item).collect();
        if !items.is_empty() {
            let mut hashes = (self.hasher)(connection.clone(), items, Some(signal.clone())).await?.into_iter();
            for plan in plans.iter_mut().filter(|plan| plan.check.is_some()) {
                plan.box_hash = hashes.next().flatten();
            }
        }

        for Plan { file, target, check, box_hash } in &plans {
            signal.throw_if_aborted()?;
            let same = check.is_some() && *box_hash == Some(sha256_file(target).await?);
            let mirrored = match check {
                Some(Check::Prefix(host_size)) if same => self.append_tail(connection, &file.r#box, file.size, target, *host_size, signal).await,
                Some(Check::Whole) if same => Ok(()),
                _ => self.copy_whole(connection, file, target, signal).await,
            };
            match mirrored {
                Ok(()) => self.remember(connection.box_id(), &file.r#box, file.size, file.mtime_ms, target).await,
                Err(error) if !connection.connected() || signal.aborted() => return Err(error),
                Err(error) => self.warn(connection, &format!("mirroring {target} failed: {}", error.message())),
            }
        }
        Ok(())
    }

    /// Append the box file's bytes [host_size, size) to the host file (opened without following a link); on failure the host file is cut back.
    async fn append_tail(&self, connection: &Connection, box_file: &str, size: i64, target: &str, host_size: i64, signal: &AbortSignal) -> Result<()> {
        let handle = rt::fs::open(target, OPEN_EXISTING_NOFOLLOW).await?;
        let append = async || -> Result<()> {
            if handle.stat().await?.size != host_size {
                return Err(Error::new("the host copy changed meanwhile"));
            }
            let options = BoxReadFileOptions { offset: Some(host_size), length: Some(size - host_size), signal: Some(signal.clone()) };
            let stream = connection.read_file(&box_path_of(&**connection, box_file)?, options).await?;
            let write = async || -> Result<()> {
                let mut position = host_size;
                let mut chunks = stream.iter();
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk?;
                    let length = chunk.len() as i64;
                    if position + length > size {
                        return Err(Error::new("the box sent more than it said"));
                    }
                    let written = handle.write(&chunk, Some(position)).await?;
                    if written != chunk.len() {
                        return Err(Error::new(format!("short write: {written} of {length} bytes")));
                    }
                    position += length;
                }
                if position != size {
                    return Err(Error::new(format!("short read: {} of {} bytes", position - host_size, size - host_size)));
                }
                handle.sync().await
            };
            let written = write().await;
            if written.is_err() {
                stream.destroy();
                let _ = handle.truncate(host_size).await;
            }
            written
        };
        let appended = append().await;
        handle.close().await?;
        appended
    }

    /// The whole box file, streamed to a temp file beside `target` and renamed over it.
    async fn copy_whole(&self, connection: &Connection, file: &FileToMirror, target: &str, signal: &AbortSignal) -> Result<()> {
        let source: HostWriteSource = if file.size > 0 {
            let options = BoxReadFileOptions { length: Some(file.size), signal: Some(signal.clone()), ..Default::default() };
            connection.read_file(&box_path_of(&**connection, &file.r#box)?, options).await?.into()
        } else {
            HostWriteSource::Chunks(Vec::new())
        };
        let check = |written: &HostWritten| (written.bytes != file.size).then(|| format!("short read: {} of {} bytes", written.bytes, file.size));
        write_host_stream_atomic(target, source, 0o600, HostWriteOptions { max_bytes: file.size, check: Some(&check) }).await?;
        Ok(())
    }

    // Resume

    /// Push one dir pair's host files into the box (see "Resume" in the module doc).
    async fn push_pair(&self, connection: &Connection, pair: &DirPair, rels: &[String], signal: &AbortSignal) -> Result<()> {
        /// The box hash asked for (whole file, or its first `length` bytes) and the host bytes to compare it with (`None`: the whole file).
        struct Asked {
            length: Option<i64>,
            host_length: Option<i64>,
        }
        struct Plan<'a> {
            rel: &'a str,
            r#box: String,
            host: String,
            host_size: i64,
            info: Option<BoxFsStat>,
            asked: Option<Asked>,
            box_hash: Option<String>,
        }
        let mut plans: Vec<Plan<'_>> = Vec::new();
        for rel in rels {
            let host = format!("{}/{rel}", pair.host);
            let Some(local) = rt::fs::stat(&host).await.ok().filter(|local| local.is_file()) else { continue };
            let in_box = format!("{}/{rel}", pair.r#box);
            let info = box_stat(&**connection, &in_box, Some(signal)).await?.filter(|info| info.kind == BoxFsKind::File);
            let asked = match &info {
                Some(info) if info.size == local.size => Some(Asked { length: None, host_length: None }),
                Some(info) if rel.ends_with(".jsonl") && info.size > local.size => Some(Asked { length: Some(local.size), host_length: None }),
                Some(info) if rel.ends_with(".jsonl") => Some(Asked { length: None, host_length: Some(info.size) }),
                _ => None,
            };
            plans.push(Plan { rel, r#box: in_box, host, host_size: local.size, info, asked, box_hash: None });
        }
        let item = |plan: &Plan<'_>| plan.asked.as_ref().map(|asked| BoxHashItem { path: plan.r#box.clone(), length: asked.length });
        let items: Vec<BoxHashItem> = plans.iter().filter_map(item).collect();
        if !items.is_empty() {
            let mut hashes = (self.hasher)(connection.clone(), items, Some(signal.clone())).await?.into_iter();
            for plan in plans.iter_mut().filter(|plan| plan.asked.is_some()) {
                plan.box_hash = hashes.next().flatten();
            }
        }

        enum Action {
            Push,
            Same,
            PullTail,
            Diverged,
        }
        for plan in &plans {
            signal.throw_if_aborted()?;
            let mut action = Action::Push;
            if let Some(info) = &plan.info {
                let unchanged = self.box_unchanged_since_sync(connection.box_id(), &plan.r#box, info);
                let matches = match &plan.asked {
                    None => false,
                    Some(asked) => {
                        let host_hash = match asked.host_length {
                            None => sha256_file(&plan.host).await?,
                            Some(length) => sha256_file_prefix(&plan.host, length).await?,
                        };
                        plan.box_hash == Some(host_hash)
                    }
                };
                action = if matches && info.size == plan.host_size {
                    Action::Same
                } else if matches && info.size > plan.host_size {
                    Action::PullTail // the box is ahead
                } else if matches || unchanged {
                    Action::Push // the host is ahead, or only the host changed
                } else if plan.rel.ends_with(".jsonl") && info.size < plan.host_size {
                    Action::Push // an account's old copy: the chat went on elsewhere
                } else {
                    Action::Diverged
                };
            }
            let after = match (action, &plan.info) {
                (Action::Diverged, _) => {
                    self.warn(connection, &format!("{} diverged between the host and the box; the box keeps its copy for the resume", plan.host));
                    continue;
                }
                (Action::PullTail, Some(info)) => {
                    let pull = async || -> Result<()> {
                        let target = host_target_below(&pair.host, plan.rel).await?;
                        self.append_tail(connection, &plan.r#box, info.size, &target, plan.host_size, signal).await?;
                        self.remember(connection.box_id(), &plan.r#box, info.size, info.mtime_ms, &target).await;
                        Ok(())
                    };
                    if let Err(error) = pull().await {
                        if !connection.connected() || signal.aborted() {
                            return Err(error);
                        }
                        // The box keeps its (longer) copy either way; the next pull tries again.
                        self.warn(connection, &format!("mirroring the box's newer {} failed: {}", plan.host, error.message()));
                    }
                    continue;
                }
                (Action::Same, Some(info)) => Some(info.clone()),
                _ => {
                    let data = (*create_read_stream(&plan.host, ReadStreamOptions::default())).clone();
                    write_box_file(&**connection, &plan.r#box, data.into(), 0o600).await?;
                    box_stat(&**connection, &plan.r#box, Some(signal)).await?
                }
            };
            if let Some(after) = after {
                self.remember(connection.box_id(), &plan.r#box, after.size, after.mtime_ms, &plan.host).await;
            }
        }
        Ok(())
    }

    /// Whether the box copy is as it was when last mirrored or pushed.
    fn box_unchanged_since_sync(&self, box_id: &str, box_path: &str, info: &BoxFsStat) -> bool {
        self.mirrored.borrow().get(&format!("{box_id}|{box_path}")).is_some_and(|seen| seen.size == info.size && seen.mtime_ms == info.mtime_ms)
    }

    // OpenCode

    fn opencode(&self) -> OpencodeSyncOptions {
        self.options.opencode.clone().unwrap_or_default()
    }

    /// `opencode <args>` on the host, in the session's cwd.
    async fn host_opencode(&self, request: &TranscriptRequest, args: [&str; 2], signal: &AbortSignal) -> Result<HostRunResult> {
        let host_command = self.opencode().host_command;
        let options = HostRunOptions { cwd: request.cwd.clone(), timeout_ms: OPENCODE_TIMEOUT_MS, signal: Some(signal.clone()) };
        (self.run_host)(host_command.unwrap_or_else(|| "opencode".to_owned()), args.map(str::to_owned).to_vec(), options).await
    }

    /// `opencode <args>` in the box, in its spelling of the session's cwd.
    async fn box_opencode(&self, connection: &Connection, request: &TranscriptRequest, args: [&str; 2], signal: &AbortSignal) -> Result<BoxProcessResult> {
        let box_command = self.opencode().box_command;
        let options = RunBoxProcessOptions {
            command: box_command.unwrap_or_else(|| "opencode".to_owned()),
            args: args.map(str::to_owned).to_vec(),
            cwd: Some(host_to_box_path(&connection.paths(), &request.cwd)?),
            timeout_ms: OPENCODE_TIMEOUT_MS,
            ..Default::default()
        };
        run_box_process(&**connection, options, Some(signal)).await
    }

    async fn opencode_pull(&self, connection: &Connection, request: &TranscriptRequest, signal: &AbortSignal) -> Result<()> {
        let Some(session_ref) = &request.session_ref else { return Ok(()) }; // nothing names the session yet
        let exported = self.box_opencode(connection, request, ["export", session_ref], signal).await?;
        if exported.code != Some(0) {
            return Err(Error::new(format!("opencode export failed in the box (exit {})", exit_text(exported.code))));
        }
        Self::checked_export(&exported.stdout, session_ref)?;
        let tmp = path::join(&[&rt::os::tmpdir(), &format!("orq-opencode-{}.json", rt::crypto::random_uuid())]);
        let import = async || -> Result<()> {
            rt::fs::write_file_with(&tmp, &exported.stdout, WriteFileOptions::new().mode(0o600)).await?;
            let imported = self.host_opencode(request, ["import", &tmp], signal).await?;
            if imported.code != Some(0) {
                return Err(Error::new(format!("opencode import failed on the host (exit {})", exit_text(imported.code))));
            }
            Ok(())
        };
        let imported = import().await;
        rt::fs::rm(&tmp, RmOptions::FORCE).await?;
        imported
    }

    async fn opencode_push(&self, connection: &Connection, request: &TranscriptRequest, session_ref: &str, signal: &AbortSignal) -> Result<()> {
        let exported = self.host_opencode(request, ["export", session_ref], signal).await?;
        if exported.code != Some(0) {
            return Err(Error::new(format!("opencode export failed on the host (exit {})", exit_text(exported.code))));
        }
        Self::checked_export(&exported.stdout, session_ref)?;
        let sys = connection.sys();
        let separator = if sys.os == BoxOs::Win32 { '\\' } else { '/' };
        let box_tmp = format!("{}{separator}orq-opencode-{}.json", sys.data_dir.trim_end_matches(['\\', '/']), rt::crypto::random_uuid());
        connection.write_file(&box_tmp, exported.stdout.into(), BoxWriteFileOptions { mode: Some(0o600), mkdirs: Some(true) }).await?;
        let imported = self.box_opencode(connection, request, ["import", &box_tmp], signal).await;
        let params = BoxFsRmParams { path: box_tmp, force: Some(true), ..Default::default() };
        let _ = connection.request(box_methods::FsRm, params, BoxRequestOptions::default()).await;
        let imported = imported?;
        if imported.code != Some(0) {
            return Err(Error::new(format!("opencode import failed in the box (exit {})", exit_text(imported.code))));
        }
        Ok(())
    }

    /// An export must be JSON naming the requested session (never import something else).
    fn checked_export(data: &[u8], session_ref: &str) -> Result<()> {
        let value = rt::json::parse(&rt::buffer::to_utf8(data)).map_err(|_| Error::new("opencode export did not print JSON"))?;
        if value.get("info").and_then(|info| info.get("id")).and_then(Value::as_str) != Some(session_ref) {
            return Err(Error::new("opencode export printed another session"));
        }
        Ok(())
    }

    async fn pull_now(&self, box_id: &str, request: &TranscriptRequest, signal: &AbortSignal) -> Result<()> {
        let connection = self.connection(box_id)?;
        if request.agent == BoxSyncAgent::Opencode {
            return self.opencode_pull(&connection, request, signal).await;
        }
        let mut files: Vec<FileToMirror> = Vec::new();
        let mut closed: IndexSet<String> = IndexSet::new();
        let pairs = self.dir_pairs(&connection, request, signal, false).await?;
        for pair in &pairs {
            let accept = |path: &str, is_dir: bool| Self::in_session(request, &pair.r#box, path, is_dir);
            let tree = walk_box(&*connection, std::slice::from_ref(&pair.r#box), &accept, Some(signal)).await?;
            closed.extend(tree.closed);
            for file in tree.files.into_values() {
                let rel = file.path.get(pair.r#box.len() + 1..).unwrap_or_default().to_owned();
                if !is_safe_rel_path(&rel) || rel.split('/').any(is_temp_name) {
                    continue;
                }
                let host = format!("{}/{rel}", pair.host);
                if is_denied_real_path(&host, &self.deny_roots)
                    || self.unchanged_since_mirrored(connection.box_id(), &file.path, file.size, file.mtime_ms, &host).await
                {
                    continue;
                }
                files.push(FileToMirror { r#box: file.path, base: pair.host.clone(), rel, size: file.size, mtime_ms: file.mtime_ms });
            }
        }
        self.mirror_to_host(&connection, &files, signal).await?;
        if !closed.is_empty() {
            let paths: Vec<String> = closed.into_iter().collect();
            return Err(Error::new(format!("the box's agent may not read {}", paths.join(", "))));
        }
        if request.agent == BoxSyncAgent::Claude
            && let Some(session_ref) = &request.session_ref
        {
            self.drop_moved_host_copies(&connection, &pairs, session_ref, signal).await?;
        }
        Ok(())
    }

    async fn push_now(&self, box_id: &str, request: &TranscriptRequest, signal: &AbortSignal) -> Result<()> {
        let connection = self.connection(box_id)?;
        self.share_box_history(&connection, request, signal).await?;
        let Some(session_ref) = &request.session_ref else { return Ok(()) }; // a new session has nothing to resume
        if request.agent == BoxSyncAgent::Opencode {
            return self.opencode_push(&connection, request, session_ref, signal).await;
        }
        let mut pairs = self.dir_pairs(&connection, request, signal, true).await?;
        if request.agent == BoxSyncAgent::Claude
            && let Some(hosts) = self.claude_resume_hosts(&connection, &pairs, session_ref, signal).await?
        {
            pairs.retain(|pair| hosts.contains(&pair.host));
        }
        // The host dirs are shared by every spelling; list each once.
        let mut host_files: IndexMap<&str, Vec<String>> = IndexMap::new();
        for pair in &pairs {
            if !host_files.contains_key(pair.host.as_str()) {
                host_files.insert(&pair.host, self.host_session_files(request, &pair.host).await);
            }
        }
        for pair in &pairs {
            let rels = host_files.get(pair.host.as_str()).map(Vec::as_slice).unwrap_or_default();
            self.push_pair(&connection, pair, rels, signal).await?;
        }
        Ok(())
    }
}
#[async_trait(?Send)]
impl BoxTranscriptSync for BoxTranscriptSyncService {
    async fn push_for_resume(&self, box_id: &str, request: &TranscriptRequest, signal: AbortSignal) -> Result<()> {
        check_session_ref(request)?;
        let (me, id, request) = (self.me(), box_id.to_owned(), request.clone());
        self.queue.run(box_id, async move { me.push_now(&id, &request, &signal).await }).await
    }
    async fn pull_after_turn(&self, box_id: &str, request: &TranscriptRequest, signal: AbortSignal) -> Result<()> {
        check_session_ref(request)?;
        let (me, id, request) = (self.me(), box_id.to_owned(), request.clone());
        self.queue.run(box_id, async move { me.pull_now(&id, &request, &signal).await }).await
    }
}

#[cfg(test)]
#[path = "transcripts_test.rs"]
mod transcripts_test;
