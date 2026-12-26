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
use orq_adapter_claude_2::agent_host::adapters::claude::goal::{ClaudeGoalStatusRow, parse_goal_status_row};
use rt::{Error, Result, buffer, fs, json, path};
use std::cell::{Cell, RefCell};

/// At most this many bytes per `read()` (goals §6.1.4).
const GOAL_TRANSCRIPT_READ_BYTES: usize = 1024 * 1024;

/// The SDK's `sanitizePath` keeps a project dir name whole up to this length; past it the name is cut here and a hash follows,
/// a hash the Bun-compiled CLI computes differently from the Node SDK, so it is matched by prefix.
const CLAUDE_PROJECT_DIR_NAME_MAX: usize = 200;

const GOAL_STATUS_NEEDLE: &[u8] = b"\"goal_status\"";
const NEWLINE: u8 = b'\n';

/// The CLI's name for a project's transcript dir: every UTF-16 unit outside [A-Za-z0-9] is `-`.
fn claude_project_dir_name(path: &str) -> String {
    path.encode_utf16().map(|unit| u8::try_from(unit).ok().filter(u8::is_ascii_alphanumeric).map_or('-', char::from)).collect()
}

async fn is_file(path: &str) -> bool {
    fs::stat(path).await.is_ok_and(|stats| stats.is_file())
}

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
    if !rt::re!(r"^[\w.-]+$").test(&input.session_id) {
        return None;
    }
    let projects_dir = path::join(&[&input.config_dir, "projects"]);
    let file_name = format!("{}.jsonl", input.session_id);
    let mut names = vec![claude_project_dir_name(&input.cwd)];
    if let Ok(real) = fs::realpath(&input.cwd).await
        && real != input.cwd
    {
        names.push(claude_project_dir_name(&real));
    }
    let mut entries: Option<Vec<String>> = None;
    for name in names {
        if name.len() <= CLAUDE_PROJECT_DIR_NAME_MAX {
            let candidate = path::join(&[&projects_dir, &name, &file_name]);
            if is_file(&candidate).await {
                return Some(candidate);
            }
            continue;
        }
        if entries.is_none() {
            entries = Some(fs::readdir(&projects_dir).await.unwrap_or_default());
        }
        let prefix = format!("{}-", &name[..CLAUDE_PROJECT_DIR_NAME_MAX]);
        for entry in entries.iter().flatten().filter(|entry| entry.starts_with(&prefix)) {
            let candidate = path::join(&[&projects_dir, entry, &file_name]);
            if is_file(&candidate).await {
                return Some(candidate);
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ReadPosition {
    /// The first byte not yet read: always the start of a line, unless `skipping`.
    offset: i64,
    /// Inside a line longer than one whole read: drop bytes up to the next newline.
    skipping: bool,
}

struct ReadTarget {
    session_id: String,
    path: String,
    from: ReadPosition,
    generation: i64,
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
        let Some(target) = self.target(session_id).await else { return Ok(None) };
        let mut rows = Vec::new();
        let Some(scanned) = self.scan(&target, target.from, Some(1), &mut |row| rows.push(row)).await? else { return Ok(None) };
        self.commit(&target, scanned.position);
        Ok(Some(ClaudeGoalTranscriptChunk { rows, more: scanned.more }))
    }

    /// The whole transcript's LAST `goal_status` row, what `--resume`'s restore rule reads (goals §6.1.5), leaving the position at the end, so
    /// the next [`Self::read_new`] starts from the tail. `None` when there is no transcript.
    pub async fn read_last(&self, session_id: &str) -> Result<Option<ClaudeGoalTranscriptLast>> {
        let Some(target) = self.target(session_id).await else { return Ok(None) };
        let mut last = None;
        // All of it before anything is committed: a scan that stopped half-way would leave the position inside rows older than this session,
        // where an earlier run of the same goal may have been met. A failed scan leaves the position unplaced, and `anchor_at_tail` then
        // starts at the end instead.
        let Some(scanned) = self.scan(&target, ReadPosition::default(), None, &mut |row| last = Some(row)).await? else { return Ok(None) };
        self.commit(&target, scanned.position);
        Ok(Some(ClaudeGoalTranscriptLast { row: last }))
    }

    /// Jump to the end of the transcript: a goal set from here on is judged only by rows written after this point, never by a previous run of
    /// the same condition (goals §6.1.4, "start at the set point"). `false` when there is no transcript yet: reading then starts from its
    /// first byte anyway.
    pub async fn mark_set_point(&self, session_id: &str) -> Result<bool> {
        let Some(target) = self.target(session_id).await else { return Ok(false) };
        match self.place_at_end(&target).await {
            Ok(()) => Ok(true),
            Err(error) if is_missing(&error) => {
                self.forget_path(&target);
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    async fn place_at_end(&self, target: &ReadTarget) -> Result<()> {
        let handle = fs::open(&target.path, "r").await?;
        let placed = async {
            let size = handle.stat().await?.size;
            if size > 0 && size != target.from.offset {
                // The CLI may be mid-way through writing a line: resume after it.
                let last = handle.read_up_to(1, Some(size - 1)).await?;
                self.commit(target, ReadPosition { offset: size, skipping: last.first() != Some(&NEWLINE) });
            } else {
                self.commit(target, target.from);
            }
            Ok(())
        }
        .await;
        handle.close().await?;
        placed
    }

    /// "Else the tail" (goals §6.1.4): when nothing has placed the read position in this session's file yet (the resume scan failed or ran out
    /// of time), start from its end rather than its first byte, where an earlier run of the same goal may have been met. A position already
    /// placed is kept, so a row written after the scan is never skipped.
    pub async fn anchor_at_tail(&self, session_id: &str) -> Result<bool> {
        if self.session_id.borrow().as_deref() == Some(session_id) && self.positioned.get() {
            return Ok(true);
        }
        self.mark_set_point(session_id).await
    }

    /// Whatever read is in flight will not move the position when it lands.
    pub fn abandon_pending(&self) {
        self.generation.set(self.generation.get() + 1);
    }

    async fn target(&self, session_id: &str) -> Option<ReadTarget> {
        let is_current = || self.session_id.borrow().as_deref() == Some(session_id);
        if !is_current() {
            // A new session id is a new file (a fork writes its own), read from its first byte.
            self.session_id.replace(Some(session_id.to_owned()));
            self.path.replace(None);
            self.position.take();
            self.positioned.set(false);
        }
        let generation = self.generation.get();
        let known = self.path.borrow().clone();
        let path = match known {
            Some(path) => path,
            None => {
                let input =
                    LocateClaudeTranscriptInput { config_dir: self.config_dir.clone(), cwd: self.cwd.clone(), session_id: session_id.to_owned() };
                let path = locate_claude_transcript(&input).await?;
                if is_current() {
                    self.path.replace(Some(path.clone()));
                }
                path
            }
        };
        Some(ReadTarget { session_id: session_id.to_owned(), path, from: self.position.get(), generation })
    }

    async fn scan(
        &self,
        target: &ReadTarget,
        from: ReadPosition,
        max_reads: Option<usize>,
        on_row: &mut dyn FnMut(ClaudeGoalStatusRow),
    ) -> Result<Option<ScanResult>> {
        match scan_goal_status_rows(&target.path, from, GOAL_TRANSCRIPT_READ_BYTES, max_reads, on_row).await {
            Ok(scanned) => Ok(Some(scanned)),
            Err(error) if is_missing(&error) => {
                self.forget_path(target);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn commit(&self, target: &ReadTarget, next: ReadPosition) {
        if target.generation != self.generation.get() || self.session_id.borrow().as_ref() != Some(&target.session_id) {
            return;
        }
        self.position.set(next);
        self.positioned.set(true);
    }

    fn forget_path(&self, target: &ReadTarget) {
        if self.session_id.borrow().as_ref() == Some(&target.session_id) && self.path.borrow().as_ref() == Some(&target.path) {
            self.path.replace(None);
        }
    }
}

fn is_missing(error: &Error) -> bool {
    matches!(error.code(), Some("ENOENT" | "ENOTDIR"))
}

struct ScanResult {
    /// Where the next read starts.
    position: ReadPosition,
    /// The read budget ran out with bytes still to read; a line being written is not "more".
    more: bool,
}

/// Walk `path` from `from` towards the size it had when opened, at most `max_reads` reads (`None`: no limit) of `max_read_bytes`, handing
/// every `goal_status` row to `on_row`, and answer where the next read starts.
async fn scan_goal_status_rows(
    path: &str,
    from: ReadPosition,
    max_read_bytes: usize,
    max_reads: Option<usize>,
    on_row: &mut dyn FnMut(ClaudeGoalStatusRow),
) -> Result<ScanResult> {
    let handle = fs::open(path, "r").await?;
    let scanned = scan_handle(&handle, from, max_read_bytes, max_reads, on_row).await;
    handle.close().await?;
    scanned
}

async fn scan_handle(
    handle: &fs::FileHandle,
    from: ReadPosition,
    max_read_bytes: usize,
    max_reads: Option<usize>,
    on_row: &mut dyn FnMut(ClaudeGoalStatusRow),
) -> Result<ScanResult> {
    let size = handle.stat().await?.size;
    let ReadPosition { mut offset, mut skipping } = from;
    if size < offset {
        // Truncated or replaced under us: the old position means nothing now.
        offset = 0;
        skipping = false;
    }
    if offset >= size {
        return Ok(ScanResult { position: ReadPosition { offset, skipping }, more: false });
    }
    let left = |offset: i64| usize::try_from(size - offset).unwrap_or(0);
    let mut reads = 0;
    while offset < size {
        if max_reads.is_some_and(|max| reads >= max) {
            return Ok(ScanResult { position: ReadPosition { offset, skipping }, more: true });
        }
        reads += 1;
        let want = max_read_bytes.min(left(offset));
        let chunk = handle.read_up_to(want, Some(offset)).await?;
        if chunk.is_empty() {
            break;
        }
        let bytes_read = chunk.len() as i64;
        let mut start = 0;
        if skipping {
            let Some(newline) = buffer::index_of(&chunk, &[NEWLINE], 0) else {
                offset += bytes_read;
                continue;
            };
            start = newline + 1;
            skipping = false;
        }
        let Some(end) = buffer::last_index_of(&chunk, &[NEWLINE]).filter(|end| *end >= start) else {
            // No whole line left in this read.
            if start == 0 && chunk.len() == max_read_bytes {
                // One line longer than a whole read: never a goal row.
                skipping = true;
                offset += bytes_read;
                continue;
            }
            offset += start as i64;
            if chunk.len() < want || offset + (bytes_read - start as i64) >= size {
                // The last line is still being written: read it whole next time.
                break;
            }
            continue;
        };
        scan_lines(&chunk, start, end, on_row);
        let read_to_end = offset + bytes_read >= size;
        offset += end as i64 + 1;
        if read_to_end {
            // Whatever is left past the last newline is a line still being written: nothing more to read now.
            break;
        }
    }
    Ok(ScanResult { position: ReadPosition { offset, skipping }, more: false })
}

/// The goal rows among the whole lines of `chunk[start..=end]` (`end` is a newline).
fn scan_lines(chunk: &[u8], start: usize, end: usize, on_row: &mut dyn FnMut(ClaudeGoalStatusRow)) {
    let mut from = start;
    while from < end {
        let Some(hit) = buffer::index_of(chunk, GOAL_STATUS_NEEDLE, from).filter(|hit| *hit < end) else {
            return;
        };
        let line_start = buffer::last_index_of(&chunk[..hit], &[NEWLINE]).map_or(start, |newline| start.max(newline + 1));
        let line_end = buffer::index_of(chunk, &[NEWLINE], hit).unwrap_or(end);
        if let Some(row) = parse_line(&chunk[line_start..line_end]) {
            on_row(row);
        }
        from = line_end + 1;
    }
}

fn parse_line(line: &[u8]) -> Option<ClaudeGoalStatusRow> {
    parse_goal_status_row(&json::parse(&buffer::to_utf8(line)).ok()?)
}

#[cfg(test)]
#[path = "goal_transcript_test.rs"]
mod goal_transcript_test;
