//! Port of apps/daemon/src/agent-host/adapters/claude/goal-transcript.ts
//!
//! Claude adapter: the `goal_status` rows of the CLI's own transcript (goals §3.1, §6.1 items 4 and 5).
//!
//! A goal that is met, judged impossible, or cleared by an unrecoverable error says NOTHING on stdout: only the transcript records it, as an
//! `attachment` row of type `goal_status` (`goal.rs`, [`ClaudeGoalStatusRow`]). So the session reads that file: after every `result` while a
//! goal is running, and once when a resumed session starts, to apply the CLI's own restore rule.
//!
//! The file is `<CLAUDE_CONFIG_DIR>/projects/<cwd slug>/<session id>.jsonl`. The adapter's history reader cannot serve this: it goes through
//! the SDK's `get_session_messages`, which returns `user`/`assistant`/`system` rows only, never an attachment, and spawns a worker for
//! another account's home. A managed account home symlinks `projects/` back at the shared one, so an account switch finds the same file.
//!
//! Every read is incremental and bounded: at most [`GOAL_TRANSCRIPT_READ_BYTES`] per `read()`, only whole lines, and a line is JSON-parsed only
//! when it holds the bytes `"goal_status"`: a real transcript runs to tens of megabytes of tool output. A line still being written is left for
//! the next read; a line longer than one whole read is skipped, because a `goal_status` row never is.
//!
//! Nothing here fails for a transcript that is not there: that answers `None`, and the session's debug line says so. Other I/O errors do fail,
//! and the session logs them at debug level too (goals §6.1.4).
use orq_adapter_claude_2::agent_host::adapters::claude::goal::ClaudeGoalStatusRow;
use rt::Result;
use std::cell::{Cell, RefCell};

/// At most this many bytes per `read()` (goals §6.1.4).
const GOAL_TRANSCRIPT_READ_BYTES: usize = 1024 * 1024;

/// The SDK's `sanitizePath` keeps a project dir name whole up to this length (UTF-16 units); past it the name is cut here and a hash follows,
/// a hash the Bun-compiled CLI computes differently from the Node SDK, so it is matched by prefix.
const CLAUDE_PROJECT_DIR_NAME_MAX: i64 = 200;

/// [`locate_claude_transcript`]'s argument, and `stopped_subagents.rs`'s.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocateClaudeTranscriptInput {
    pub config_dir: String,
    pub cwd: String,
    pub session_id: String,
}

/// Where `session_id`'s transcript is, or `None`. The cwd as given first, then its real path (the CLI may have resolved a symlink); a name
/// past the SDK's length limit is matched on its prefix, and only a dir that actually holds this session's file is taken. Never fails.
pub async fn locate_claude_transcript(input: &LocateClaudeTranscriptInput) -> Option<String> {
    todo!()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ReadPosition {
    /// The first byte not yet read: always the start of a line, unless `skipping`.
    offset: i64,
    /// Inside a line longer than one whole read: drop bytes up to the next newline.
    skipping: bool,
}

/// [`ClaudeGoalTranscript::new`]'s argument.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeGoalTranscriptOptions {
    pub config_dir: String,
    pub cwd: String,
}

/// [`ClaudeGoalTranscript::read_new`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeGoalTranscriptChunk {
    /// In file order.
    pub rows: Vec<ClaudeGoalStatusRow>,
    /// The transcript holds further bytes to read now.
    pub more: bool,
}

/// [`ClaudeGoalTranscript::read_last`]'s answer: `row` is `None` when the transcript has no goal row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeGoalTranscriptLast {
    pub row: Option<ClaudeGoalStatusRow>,
}

/// One session's read position in its transcript. The session serialises every call; [`Self::abandon_pending`] is how a read that outlived
/// its deadline is kept from moving the position after the session has moved on. Hold it in an `Rc`: a read handed to `with_deadline` owns
/// a clone.
pub struct ClaudeGoalTranscript {
    config_dir: String,
    cwd: String,
    session_id: RefCell<Option<String>>,
    path: RefCell<Option<String>>,
    position: Cell<ReadPosition>,
    /// True once a read or a set point has placed `position` in this file.
    positioned: Cell<bool>,
    generation: Cell<i64>,
}

impl ClaudeGoalTranscript {
    /// A reader that has read nothing yet.
    pub fn new(options: ClaudeGoalTranscriptOptions) -> Self {
        Self {
            config_dir: options.config_dir,
            cwd: options.cwd,
            session_id: RefCell::default(),
            path: RefCell::default(),
            position: Cell::default(),
            positioned: Cell::default(),
            generation: Cell::default(),
        }
    }

    /// The `goal_status` rows of the next chunk written since the last read: ONE read (at most [`GOAL_TRANSCRIPT_READ_BYTES`]), its position
    /// committed at once, whole lines only. One chunk per call is what makes a huge delta finish: a whole-delta read that ran out of time
    /// would commit nothing and start over from the same offset every time. `None` when the transcript does not exist (yet).
    pub async fn read_new(&self, session_id: &str) -> Result<Option<ClaudeGoalTranscriptChunk>> {
        todo!()
    }

    /// The whole transcript's LAST `goal_status` row, what `--resume`'s restore rule reads (goals §6.1.5), leaving the position at the end, so
    /// the next [`Self::read_new`] starts from the tail. `None` when there is no transcript.
    pub async fn read_last(&self, session_id: &str) -> Result<Option<ClaudeGoalTranscriptLast>> {
        todo!()
    }

    /// Jump to the end of the transcript: a goal set from here on is judged only by rows written after this point, never by a previous run of
    /// the same condition (goals §6.1.4, "start at the set point"). `false` when there is no transcript yet: reading then starts from its
    /// first byte anyway.
    pub async fn mark_set_point(&self, session_id: &str) -> Result<bool> {
        todo!()
    }

    /// "Else the tail" (goals §6.1.4): when nothing has placed the read position in this session's file yet (the resume scan failed or ran out
    /// of time), start from its end rather than its first byte, where an earlier run of the same goal may have been met. A position already
    /// placed is kept, so a row written after the scan is never skipped.
    pub async fn anchor_at_tail(&self, session_id: &str) -> Result<bool> {
        todo!()
    }

    /// Whatever read is in flight will not move the position when it lands.
    pub fn abandon_pending(&self) {
        self.generation.set(self.generation.get() + 1);
    }
}
