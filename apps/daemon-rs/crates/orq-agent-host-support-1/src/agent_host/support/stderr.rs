//! Port of apps/daemon/src/agent-host/support/stderr.ts
//!
//! Provider stderr capture, classification and redaction (spec §3.1 "stderr is captured, not discarded"). Ported from T3 Code
//! (MIT): `apps/server/src/provider/acp/AcpStderr.ts` (the 4 KiB ring tail and the redaction) and
//! `apps/server/src/provider/Layers/CodexSessionRuntime.ts:670-688` (`classifyCodexStderrLine`).
//!
//! The excerpt is redacted **before it leaves the host**: it is shown to the user and written to `events.ndjson`.
use std::cell::RefCell;

rt::string_enum! {
    /// What one classified stderr line becomes.
    pub enum StderrLineClass { Drop = "drop", Warning = "warning", Error = "error" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassifiedStderrLine {
    /// The line, ANSI-stripped and redacted.
    pub text: String,
    pub class: StderrLineClass,
}

/// Strip ANSI escape sequences (colour, cursor moves, OSC titles).
pub fn strip_ansi(value: &str) -> String {
    let _ = value;
    todo!()
}

/// What [`redact_stderr`] masks besides credential shapes. Empty by default.
#[derive(Clone, Copy, Debug, Default)]
pub struct RedactOptions<'a> {
    /// Absolute home paths collapsed to `~`, longest first, so a nested home is not half-replaced by its parent.
    pub home_dirs: &'a [String],
    /// Exact secrets the HOST itself injected, masked verbatim, longest first: a bare hex token matches none of the shapes.
    /// Shorter than 8 characters is ignored.
    pub literals: &'a [String],
}

/// Mask credential-shaped text (pairing URLs, credential headers, bearer and API tokens) and collapse home paths, each in its
/// plain and its percent-encoded spelling. Applied to every line before it becomes an event.
pub fn redact_stderr(value: &str, options: RedactOptions<'_>) -> String {
    let _ = (value, options);
    todo!()
}

/// Options of [`classify_stderr_line`] and [`StderrCapture`].
#[derive(Clone, Debug, Default)]
pub struct ClassifyOptions {
    /// See [`RedactOptions::home_dirs`].
    pub home_dirs: Vec<String>,
    /// See [`RedactOptions::literals`].
    pub literals: Vec<String>,
    /// Lower-case snippets of lines to drop; the default list when `None`.
    pub benign_snippets: Option<Vec<String>>,
    /// Lower-case snippets of lines that are errors; the default list when `None`.
    pub fatal_snippets: Option<Vec<String>>,
}

impl ClassifyOptions {
    /// Its redaction half.
    pub fn redact(&self) -> RedactOptions<'_> {
        RedactOptions { home_dirs: &self.home_dirs, literals: &self.literals }
    }
}

/// ANSI-strip, redact, then classify one line: log lines below ERROR and the benign list are dropped, the fatal list becomes an
/// error unless the line is leveled below FATAL, everything else a warning. A blank line is dropped.
pub fn classify_stderr_line(raw: &str, options: &ClassifyOptions) -> ClassifiedStderrLine {
    let _ = (raw, options.redact());
    todo!()
}

/// Splits a child's stderr into lines (carrying a remainder), classifies each one, and keeps a bounded rolling tail (4 KiB) so
/// an exit error can carry an excerpt. The tail holds the REDACTED text: nothing unredacted is ever retained.
#[derive(Default)]
pub struct StderrCapture {
    remainder: RefCell<String>,
    tail: RefCell<String>,
    options: ClassifyOptions,
}

impl StderrCapture {
    pub fn new(options: ClassifyOptions) -> Self {
        StderrCapture { options, ..Default::default() }
    }

    /// Feed a chunk (bytes or text); returns the classified lines it completed.
    pub fn push(&self, chunk: impl AsRef<[u8]>) -> Vec<ClassifiedStderrLine> {
        let _ = (chunk.as_ref(), &self.remainder, &self.options);
        todo!()
    }

    /// Classify whatever is left when the stream ends.
    pub fn flush(&self) -> Vec<ClassifiedStderrLine> {
        todo!()
    }

    /// The redacted rolling tail, safe to attach to an exit error.
    pub fn excerpt(&self) -> String {
        self.tail.borrow().clone()
    }
}
