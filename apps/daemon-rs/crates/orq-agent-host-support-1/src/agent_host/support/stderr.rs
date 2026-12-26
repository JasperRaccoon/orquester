//! Port of apps/daemon/src/agent-host/support/stderr.ts
//!
//! Provider stderr capture, classification and redaction (spec §3.1 "stderr is captured, not discarded"). Ported from T3 Code
//! (MIT): `apps/server/src/provider/acp/AcpStderr.ts` (the 4 KiB ring tail and the redaction) and
//! `apps/server/src/provider/Layers/CodexSessionRuntime.ts:670-688` (`classifyCodexStderrLine`).
//!
//! The excerpt is redacted **before it leaves the host**: it is shown to the user and written to `events.ndjson`.
use rt::{Regex, str16};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::HashMap;

/// The bounded tail an exit error carries an excerpt from.
const STDERR_TAIL_BYTES: usize = 4096;
/// Home dirs are a handful per host (the daemon's, each account's); bounded all the same.
const ENCODED_HOME_PATTERNS_MAX: usize = 64;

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
    // OSC before CSI: the CSI alternative's parameter class contains `]`, so it would otherwise swallow the `\u001b]` of an OSC
    // sequence and leave its payload in the output.
    rt::re!(r"\u001B\][^\u0007\u001B]*(?:\u0007|\u001B\\)|[\u001B\u009B][[\]()#;?]*(?:\d{1,4}(?:;\d{0,4})*)?[0-9A-PR-TZcf-nqry=><]", "g").replace(value, "")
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

thread_local! {
    /// Compiled once per dir: the redactor runs on every string of every raw frame of every adapter.
    static ENCODED_HOME_PATTERNS: RefCell<HashMap<String, Option<Regex>>> = RefCell::default();
}

/// `text` with the percent-encoded spelling of `dir`, in either hex case, collapsed to `~`. Grok keys its session dirs by the
/// URL-encoded cwd, so collapsing the plain spelling alone let the home through.
fn collapse_encoded_home(text: String, dir: &str) -> String {
    ENCODED_HOME_PATTERNS.with_borrow_mut(|patterns| {
        if !patterns.contains_key(dir) {
            if patterns.len() >= ENCODED_HOME_PATTERNS_MAX {
                patterns.clear();
            }
            patterns.insert(dir.to_owned(), encoded_home_pattern(dir));
        }
        match patterns.get(dir) {
            Some(Some(pattern)) => pattern.replace(&text, "~"),
            _ => text,
        }
    })
}

/// `None` when `dir` encodes to itself.
fn encoded_home_pattern(dir: &str) -> Option<Regex> {
    let encoded = rt::uri::encode_uri_component(dir);
    if encoded == dir {
        return None;
    }
    let either_case = |m: &rt::regex::Match<'_>| format!("%(?:{}|{})", m.str(1), m.str(1).to_lowercase());
    let pattern = rt::re!("%([0-9A-F]{2})", "g").replace_with(&rt::regex::escape(&encoded), either_case);
    Regex::new(&pattern, "g").ok()
}

/// The entries of at least `min` characters, longest first.
fn longest_first(list: &[String], min: usize) -> Vec<&str> {
    let mut list: Vec<&str> = list.iter().map(String::as_str).filter(|entry| str16::len(entry) >= min).collect();
    list.sort_by_key(|entry| Reverse(str16::len(entry)));
    list
}

/// Mask credential-shaped text (pairing URLs, credential headers, bearer and API tokens) and collapse home paths, each in its
/// plain and its percent-encoded spelling. Applied to every line before it becomes an event.
pub fn redact_stderr(value: &str, options: RedactOptions<'_>) -> String {
    // NUL bytes first: they can split a pattern in two.
    let mut out = value.replace('\0', "");
    for dir in longest_first(options.home_dirs, 2) {
        out = out.replace(dir, "~");
        // Only a value holding a `%` can hold the encoded spelling.
        if out.contains('%') {
            out = collapse_encoded_home(out, dir);
        }
    }

    // A device-pairing URL is a bearer credential: anyone who opens it completes the sign-in.
    out = rt::re!(r"https?:\/\/[^\s]*\/pair#[^\s]*", "gi").replace(&out, "[pairing-url]");
    // The whole header value, spaces included, without consuming the next line.
    out = rt::re!(r"\b(authorization|x-api-key|proxy-authorization)\b(\s*[:=]\s*)\S.*$", "gim").replace(&out, "$1$2[redacted]");
    out = rt::re!(r"\bBearer\s+[A-Za-z0-9._~+/-]+=*", "gi").replace(&out, "Bearer [redacted]");
    // The length floors keep a bare `sk-` or a prose "ghp_" from being masked.
    out = rt::re!(r"\b(?:sk-[A-Za-z0-9_-]{8,}|gh[pousr]_[A-Za-z0-9]{16,}|xox[abprs]-[A-Za-z0-9-]{8,})", "g").replace(&out, "[redacted]");
    // Exact host-injected secrets last: this only catches what the shapes cannot see.
    for literal in longest_first(options.literals, 8) {
        out = out.replace(literal, "[redacted]");
    }
    out
}

/// Routine noise every provider prints, dropped outright: surfacing it would train the user to ignore the warning row. Matched
/// case-insensitively against the stripped line.
const DEFAULT_BENIGN_SNIPPETS: [&str; 6] = [
    "state db missing rollout path for thread",
    "record_discrepancy",
    "falling_back",
    "experimentalwarning",
    "deprecationwarning",
    "punycode module is deprecated",
];

/// A line matching one of these is a `runtime.error {class: "provider_error"}`: the child is not going to recover on its own and
/// the user must act.
const DEFAULT_FATAL_SNIPPETS: [&str; 11] = [
    "command not found",
    "no such file or directory",
    "permission denied",
    "eacces",
    "enoent",
    "not logged in",
    "not authenticated",
    "invalid api key",
    "unauthorized",
    "panic:",
    "fatal error",
];

/// Whether `line` holds one of `snippets`, or of `defaults` when there are none.
fn names_one(line: &str, snippets: Option<&[String]>, defaults: &[&str]) -> bool {
    match snippets {
        Some(snippets) => snippets.iter().any(|snippet| line.contains(snippet.as_str())),
        None => defaults.iter().any(|snippet| line.contains(snippet)),
    }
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
    let redacted = redact_stderr(&strip_ansi(raw), options.redact());
    let text = str16::trim_end(&redacted).to_owned();
    if text.is_empty() {
        return ClassifiedStderrLine { text, class: StderrLineClass::Drop };
    }

    let lower = text.to_lowercase();
    if names_one(&lower, options.benign_snippets.as_deref(), &DEFAULT_BENIGN_SNIPPETS) {
        return ClassifiedStderrLine { text, class: StderrLineClass::Drop };
    }

    // A leveled log line below FATAL is the child reporting a condition it is handling: it is alive to log it. Codex logs a
    // failed tool call as `ERROR codex_core::tools::router: … No such file or directory` and carries on with the turn.
    let leveled = rt::re!(r"\b(?:TRACE|DEBUG|INFO|NOTICE|VERBOSE|WARN|WARNING|ERROR)\b").test(&text)
        && !rt::re!(r"\b(?:FATAL|CRITICAL)\b").test(&text);
    if !leveled && names_one(&lower, options.fatal_snippets.as_deref(), &DEFAULT_FATAL_SNIPPETS) {
        return ClassifiedStderrLine { text, class: StderrLineClass::Error };
    }

    // A structured log line that names a level below ERROR is noise, unless it also names ERROR (some formats print both a
    // level and a logger name).
    let class = if rt::re!(r"\b(?:TRACE|DEBUG|INFO|NOTICE|VERBOSE)\b").test(&text) && !rt::re!(r"\b(?:ERROR|FATAL|CRITICAL)\b").test(&text) {
        StderrLineClass::Drop
    } else {
        StderrLineClass::Warning
    };
    ClassifiedStderrLine { text, class }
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
        let mut pending = self.remainder.take();
        // What was left over holds no newline.
        let mut from = pending.len();
        pending.push_str(&String::from_utf8_lossy(chunk.as_ref()));

        let mut out = Vec::new();
        let mut start = 0;
        while let Some(newline) = pending[from..].find('\n').map(|at| from + at) {
            let line = &pending[start..newline];
            out.push(self.take(line.strip_suffix('\r').unwrap_or(line)));
            start = newline + 1;
            from = start;
        }
        pending.drain(..start);
        *self.remainder.borrow_mut() = pending;
        out
    }

    /// Classify whatever is left when the stream ends.
    pub fn flush(&self) -> Vec<ClassifiedStderrLine> {
        let line = self.remainder.take();
        if str16::trim(&line).is_empty() { Vec::new() } else { vec![self.take(&line)] }
    }

    /// The redacted rolling tail, safe to attach to an exit error.
    pub fn excerpt(&self) -> String {
        self.tail.borrow().clone()
    }

    fn take(&self, raw: &str) -> ClassifiedStderrLine {
        let line = classify_stderr_line(raw, &self.options);
        if !line.text.is_empty() {
            let mut tail = self.tail.borrow_mut();
            tail.push_str(&line.text);
            tail.push('\n');
            trim_front(&mut tail, STDERR_TAIL_BYTES);
        }
        line
    }
}

/// Trim from the front to a byte budget, whole lines first, never mid-character.
fn trim_front(tail: &mut String, max_bytes: usize) {
    while tail.len() > max_bytes {
        match tail.find('\n') {
            Some(newline) if newline + 1 < tail.len() => {
                tail.drain(..=newline);
            }
            // One line longer than the whole budget: keep its tail. As many CHARACTERS go as there are bytes too many.
            _ => {
                *tail = str16::slice_from(tail, (tail.len() - max_bytes) as i64).into_owned();
                break;
            }
        }
    }
}

#[cfg(test)]
#[path = "stderr_test.rs"]
mod stderr_test;
