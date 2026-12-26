//! Port of apps/daemon/src/agent-host/ingestion/text-boundary.ts
//!
//! Where a buffered stream of markdown may be cut (spec §5.6).
//!
//! A flush "never splits a code block", so the splitter reports both the last safe boundary and whether the tail is sitting inside an open
//! fence. The 250 ms timer uses the second fact to hold a fenced block back one more window; the 8 KB valve ignores it, because memory is
//! the harder bound.

/// What [`split_buffered_text`] answers: `ready` + `rest` is the whole text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferedTextSplit<'a> {
    /// Safe to deliver now: the markdown before it will not change shape.
    pub ready: &'a str,
    /// Stays buffered until the next boundary or a completion.
    pub rest: &'a str,
    /// True when `rest` ends inside an unclosed fenced code block.
    pub open_fence: bool,
}

/// Splits buffered text at the last blank line, closing code fence, or list item start that is not inside an open fenced code block. Only
/// fully terminated lines count, so a trailing partial line never leaks; a list item start is the one lookahead that may sit on the partial
/// line, since tight lists have no blank lines between items and would otherwise land all at once.
pub fn split_buffered_text(text: &str) -> BufferedTextSplit<'_> {
    let _ = text;
    todo!()
}

/// Text worth appending as a message delta: more than white space, as JS's `trim` reads it.
pub fn has_renderable_text(value: Option<&str>) -> bool {
    let _ = value;
    todo!()
}

/// T3's activity-detail cap, applied to every free-text field that reaches a row. `limit` counts UTF-16 units; `None` is 180.
pub fn truncate_detail(value: &str, limit: Option<usize>) -> String {
    let _ = (value, limit);
    todo!()
}
