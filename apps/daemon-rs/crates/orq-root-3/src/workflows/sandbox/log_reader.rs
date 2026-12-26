//! Port of apps/daemon/src/workflows/sandbox/log-reader.ts
//!
//! Automated workflows, reading a sandbox attempt's stdout.log / stderr.log for the run view and the chunked log route (spec §5.6,
//! §5.7, §7.3).
//!
//! Windows are cut in BYTES (offsets carry across requests and restarts) at UTF-8 character boundaries, and redacted before they are
//! served. A secret must never leak in two halves across two windows, so a window reads a little past both of its ends (the longest
//! secret minus one byte) and moves an end that falls inside a secret to the secret's end: the secret is then served whole, as its
//! placeholder, by exactly one window. While the file may still grow (`hold_tail`), the last `max_secret_bytes - 1` bytes at its end
//! (possibly the first half of a secret still being written) and an incomplete trailing UTF-8 sequence are held back for the next
//! read.
use super::redact::SecretRedactor;
use futures::stream::LocalBoxStream;
use orq_workflows_1::workflows::contracts::Redactor;
use rt::Result;
use rt::abort::AbortSignal;
use std::rc::Rc;

/// What a log is redacted with. TS takes any `Redactor` and looks for `byteMatches` on it; here the caller says which it has.
#[derive(Clone)]
pub enum LogRedactor {
    /// Byte-aware: no secret is split across windows.
    Secret(Rc<dyn SecretRedactor>),
    /// Applied to each window's text on its own.
    Text(Rc<dyn Redactor>),
}
impl From<Rc<dyn SecretRedactor>> for LogRedactor {
    fn from(redactor: Rc<dyn SecretRedactor>) -> Self {
        Self::Secret(redactor)
    }
}
impl From<Rc<dyn Redactor>> for LogRedactor {
    fn from(redactor: Rc<dyn Redactor>) -> Self {
        Self::Text(redactor)
    }
}

/// One window of a log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogWindow {
    /// The redacted text of the window.
    pub text: String,
    /// Where the next window starts (a byte offset, at a character boundary).
    pub next_offset: i64,
    /// The window reached the end of what the file holds now.
    pub eof: bool,
    /// The file's size when read.
    pub size: i64,
}

/// [`read_log_window`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadLogWindowOptions {
    /// The file may still grow: hold back a possible secret prefix / partial character at its end.
    pub hold_tail: bool,
}

const DEFAULT_WINDOW_BYTES: i64 = 256 * 1024;

/// Read `[offset, offset + max_bytes)` of a log file (cut to character boundaries, and moved past a secret that straddles either
/// end), redacted. A missing file reads as empty. `max_bytes`: 256 KiB when `None`.
pub async fn read_log_window(
    path: &str,
    offset: i64,
    max_bytes: Option<i64>,
    redactor: Option<&LogRedactor>,
    options: ReadLogWindowOptions,
) -> Result<LogWindow> {
    todo!("{path} {offset} {max_bytes:?} {} {options:?}", redactor.is_some())
}

/// [`follow_log`]'s options.
#[derive(Clone)]
pub struct FollowLogOptions {
    /// 0 when `None`.
    pub offset: Option<i64>,
    /// Whether the log may still grow; the follow ends once it is false and everything was read.
    pub is_live: Rc<dyn Fn() -> bool>,
    pub signal: Option<AbortSignal>,
    pub redactor: Option<LogRedactor>,
}

/// Follow a log for a chunked "follow" route: yields redacted text as the file grows, and ends once the log is no longer live and
/// has been read to its end (or the signal aborts). An error is the last item. Reads only while it is polled.
pub fn follow_log(path: &str, options: FollowLogOptions) -> LocalBoxStream<'static, Result<String>> {
    todo!("{path} {:?}", options.offset)
}
