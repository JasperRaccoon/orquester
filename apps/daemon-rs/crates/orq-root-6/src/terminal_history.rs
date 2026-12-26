//! Port of apps/daemon/src/terminal-history.ts
//!
//! The hot replay ring a PTY session keeps in daemon memory, and the filter that keeps terminal query traffic out of it.
//!
//! The ring is what the direct-PTY backend replays to a (re)connecting client, and what the tmux backend falls back to once a pane is gone.
//! Appends cost O(chunk): output is stored as chunks with a running size, and the full string is only built when a client asks for a
//! replay. Trimming drops whole chunks from the front and cuts the first one at a line or escape-sequence start when one is close, never
//! inside a surrogate pair.
//!
//! Replayed bytes are fed to a fresh xterm, which answers any terminal QUERY in them (device attributes, cursor position, colours, modes)
//! into the live shell, where the replies land as junk at the prompt. So query and reply sequences are stripped as output enters the ring.
//! Live output is never filtered: a program asking a question now must get its answer.
use std::collections::VecDeque;

/// UTF-16 code units the ring retains.
const TERMINAL_REPLAY_MAX_CHARS: usize = 256 * 1024;
/// Small appends are joined into the newest chunk up to this length.
const CHUNK_CHARS: usize = 16 * 1024;
/// How far past the minimum cut trimming looks for a line or sequence start.
const SAFE_CUT_SCAN: usize = 1024;
/// An unterminated sequence longer than this is stored as is, unclassified.
const MAX_PENDING_SEQUENCE: usize = 16 * 1024;

/// A stored piece of output with its length in UTF-16 units.
#[derive(Debug)]
struct Chunk {
    text: String,
    units: usize,
}

/// The replay ring of one session.
#[derive(Debug)]
pub struct TerminalOutputRing {
    max_chars: usize,
    chunks: VecDeque<Chunk>,
    /// Retained UTF-16 units.
    size: usize,
    /// An incomplete control sequence held until its end arrives (see [`sanitize_terminal_replay_chunk`]).
    pending: String,
    cached: Option<String>,
}
impl Default for TerminalOutputRing {
    fn default() -> Self {
        Self::with_max_chars(TERMINAL_REPLAY_MAX_CHARS)
    }
}
impl TerminalOutputRing {
    /// A ring of the default retention, 256 Ki UTF-16 units.
    pub fn new() -> Self {
        Self::default()
    }
    /// `new TerminalOutputRing(maxChars)`.
    pub fn with_max_chars(max_chars: usize) -> Self {
        Self { max_chars, chunks: VecDeque::new(), size: 0, pending: String::new(), cached: None }
    }
    /// `length`: retained length in UTF-16 code units.
    pub fn length(&self) -> usize {
        self.size
    }
    /// Store output, without its terminal queries.
    pub fn append(&mut self, data: &str) {
        todo!()
    }
    /// The retained output, oldest first (built once until the next append).
    pub fn value(&mut self) -> String {
        todo!()
    }
    /// Forget everything.
    pub fn clear(&mut self) {
        *self = Self::with_max_chars(self.max_chars);
    }
}

/// The answer of [`sanitize_terminal_replay_chunk`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SanitizedReplayChunk {
    pub visible_text: String,
    pub pending_control_sequence: String,
}

/// Drop terminal query/response sequences from one chunk of output bound for the replay ring. `pending_control_sequence` carries a sequence
/// split across chunks: pass back what the previous call returned; it is not part of `visible_text` until its end arrives.
pub fn sanitize_terminal_replay_chunk(pending_control_sequence: &str, data: &str) -> SanitizedReplayChunk {
    todo!()
}
