//! `YAMLParseError` and `YAMLWarning`.
use crate::js::{self, PushStr, U};
use rt_core::ErrorClass;
use serde_json::{Map, Value as Json, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;

/// A one-indexed position; `col` counts UTF-16 units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinePos {
    pub line: i64,
    pub col: i64,
}

/// A `YAMLParseError` or `YAMLWarning` (told apart by `name`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YAMLError {
    /// `"YAMLParseError"` or `"YAMLWarning"`.
    pub name: &'static str,
    /// `BAD_INDENT`, `DUPLICATE_KEY`, `MISSING_CHAR`, `UNEXPECTED_TOKEN`, …
    pub code: &'static str,
    /// With `pretty_errors`, ends in ` at line L, column C:`, the source line and a `^` pointer.
    pub message: String,
    /// Start and end offset in the source, in UTF-16 units.
    pub pos: [i64; 2],
    /// `error.linePos`, set with `pretty_errors`.
    pub line_pos: Option<[LinePos; 2]>,
}
/// `YAMLParseError`.
pub type YAMLParseError = YAMLError;
/// `YAMLWarning`.
pub type YAMLWarning = YAMLError;

impl ErrorClass for YAMLError {
    fn name(&self) -> Cow<'static, str> {
        self.name.into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.into())
    }
    fn props(&self) -> Map<String, Json> {
        let mut props = Map::new();
        props.insert("pos".into(), json!(self.pos));
        if let Some(lp) = &self.line_pos {
            props.insert("linePos".into(), lp.iter().map(|p| json!({ "line": p.line, "col": p.col })).collect());
        }
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["name", "code", "pos"]
    }
}
/// `String(error)`.
impl fmt::Display for YAMLError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

/// `LineCounter`.
pub(crate) struct LineCounter {
    pub line_starts: Vec<i64>,
}
impl LineCounter {
    fn line_pos(&self, offset: i64) -> LinePos {
        let low = self.line_starts.partition_point(|&s| s < offset);
        if self.line_starts.get(low) == Some(&offset) {
            return LinePos { line: low as i64 + 1, col: 1 };
        }
        match low.checked_sub(1).and_then(|i| self.line_starts.get(i)) {
            None => LinePos { line: 0, col: offset },
            Some(start) => LinePos { line: low as i64, col: offset - start + 1 },
        }
    }
    /// The source from the start of zero-based line `i` up to the start of the next one.
    fn line<'a>(&self, src: &'a [u16], i: i64) -> &'a [u16] {
        let start = |i: i64| usize::try_from(i).ok().and_then(|i| self.line_starts.get(i)).copied();
        js::substring(src, start(i).unwrap_or(0), start(i + 1).unwrap_or(src.len() as i64))
    }
}

/// Adds the position, the source line and the pointer to the message.
pub(crate) fn prettify_error(src: &[u16], lc: &LineCounter, error: &mut YAMLError) {
    if error.pos[0] == -1 {
        return;
    }
    let line_pos = error.pos.map(|p| lc.line_pos(p));
    error.line_pos = Some(line_pos);
    let LinePos { line, col } = line_pos[0];
    error.message.push_str(&format!(" at line {line}, column {col}"));
    let mut ci = col - 1;
    let mut text = lc.line(src, line - 1);
    while let [head @ .., js::NL | js::CR] = text {
        text = head;
    }
    let mut line_str: U = text.to_vec();
    // Trim to max 80 chars, keeping the column near the middle.
    if ci >= 60 && line_str.len() > 80 {
        let trim_start = (ci - 39).min(line_str.len() as i64 - 79);
        let mut t = js::u("…");
        t.add_u(js::substring(&line_str, trim_start, i64::MAX));
        line_str = t;
        ci -= trim_start - 1;
    }
    if line_str.len() > 80 {
        line_str.truncate(79);
        line_str.add("…");
    }
    // Include the previous line when pointing at a line start.
    if line > 1 && js::substring(&line_str, 0, ci).iter().all(|&c| c == js::SP) {
        let mut prev = lc.line(src, line - 2).to_vec();
        if prev.len() > 80 {
            prev.truncate(79);
            prev.add("…\n");
        }
        prev.add_u(&line_str);
        line_str = prev;
    }
    if line_str.iter().any(|&c| c != js::SP) {
        let end = line_pos[1];
        let count = if end.line == line && end.col > col { (end.col - col).min(80 - ci).max(1) } else { 1 };
        error.message.push_str(&format!(":\n\n{}\n{}{}\n", js::s(&line_str), " ".repeat(ci.max(0) as usize), "^".repeat(count as usize)));
    }
}

type Handler = Box<dyn Fn(&str)>;
thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// Receives this thread's `process.emitWarning` texts (`[CODE] YAMLWarning: …`) instead of stderr; `None` restores stderr.
pub fn set_warning_handler(handler: Option<Handler>) {
    HANDLER.with(|h| *h.borrow_mut() = handler);
}

/// `process.emitWarning`: Node's line on stderr.
pub(crate) fn emit_warning(text: &str) {
    HANDLER.with(|h| match &*h.borrow() {
        Some(f) => f(text),
        None => eprintln!("(node:{}) {text}", std::process::id()),
    });
}
