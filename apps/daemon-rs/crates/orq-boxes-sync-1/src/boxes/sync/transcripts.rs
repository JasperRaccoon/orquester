//! Port of apps/daemon/src/boxes/sync/transcripts.ts
//!
//! `BoxTranscriptSync` (spec §8.5): provider transcripts are written in the box and mirrored to the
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
//! read and mapped to the host's own encoding of `cwd`; a resume pushes into each spelling.
//!
//! **The box is untrusted.** Every name a box lists must be one plain path segment (`walk_box` drops
//! the rest), a session id must be one too, and a host write lands only below the session dir's
//! realpath without following any link under it (`host_target_below`; appends open with
//! `O_NOFOLLOW`), never in the daemon's deny roots, and never on a temp file of either side.
//!
//! **Transfer.** `*.jsonl` files are append-only: when the host copy is a prefix of the box's
//! (checked with a hash of that prefix computed in the box), only the new tail travels; a file
//! that shrank or changed earlier bytes, and every other file, travels whole (streamed to a temp
//! file + rename on the host). Unchanged files (box and host copies as last mirrored) cost a stat
//! per side. Operations on one box run one at a time, so overlapping pulls never interleave.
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
use super::box_fs::{BoxHasher, exec_box_hasher};
use super::rules::default_sync_deny_roots;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxTranscriptSync};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::promise::Promise;
use rt::stream::Bytes;
use rt::{LocalBoxFuture, Result};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Whose session files are copied: `config_root` is the config root the CLI ran with (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`) and
/// `cwd` the session's, both host paths; `session_ref` is the provider session id, `None` for a session whose id is not known yet (pull every
/// changed file).
pub use orq_boxes_1::boxes::contracts::BoxTranscriptRequest as TranscriptRequest;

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
    /// On top of the daemon's own environment.
    pub env: Option<IndexMap<String, String>>,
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
    pub host_env: Option<IndexMap<String, String>>,
    /// The box's `opencode`. Default `opencode` (on the box PATH).
    pub box_command: Option<String>,
    pub box_env: Option<IndexMap<String, String>>,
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
const OPENCODE_TIMEOUT_MS: i64 = 120_000;

/// The default [`HostRunner`]: a child process with the daemon's environment and no stdin.
fn default_run_host(command: String, args: Vec<String>, options: HostRunOptions) -> LocalBoxFuture<'static, Result<HostRunResult>> {
    todo!()
}

/// Both sides of a file as they were when it was last mirrored or pushed.
#[derive(Clone, Copy)]
struct Mirrored {
    size: i64,
    mtime_ms: f64,
    host_size: i64,
    host_mtime_ms: f64,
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
    /// Per box: the tail of its operation queue.
    queues: RefCell<IndexMap<String, Promise<()>>>,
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
            queues: RefCell::default(),
            options,
        })
    }
}
#[async_trait(?Send)]
impl BoxTranscriptSync for BoxTranscriptSyncService {
    async fn push_for_resume(&self, box_id: &str, request: &TranscriptRequest, signal: AbortSignal) -> Result<()> {
        todo!()
    }
    async fn pull_after_turn(&self, box_id: &str, request: &TranscriptRequest, signal: AbortSignal) -> Result<()> {
        todo!()
    }
}
