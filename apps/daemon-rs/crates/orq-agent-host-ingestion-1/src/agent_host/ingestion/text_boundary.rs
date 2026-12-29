//! Port of apps/daemon/src/agent-host/ingestion/text-boundary.ts
//!
//! Where a buffered stream of markdown may be cut.
//!
//! A flush "never splits a code block", so the splitter reports both the last safe boundary and whether the tail is sitting inside an open
//! fence. The 250 ms timer uses the second fact to hold a fenced block back one more window; the 8 KB valve ignores it, because memory is
//! the harder bound.

use rt::{re, str16};
use std::borrow::Cow;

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

struct OpenFence<'a> {
    marker: &'a str,
    indent: usize,
}

/// Splits buffered text at the last blank line, closing code fence, or list item start that is not inside an open fenced code block. Only
/// fully terminated lines count, so a trailing partial line never leaks; a list item start is the one lookahead that may sit on the partial
/// line, since tight lists have no blank lines between items and would otherwise land all at once.
pub fn split_buffered_text(text: &str) -> BufferedTextSplit<'_> {
    // An opening fence may sit at any indentation, since fences inside list items are indented past the marker. A closing fence may be
    // indented at most three spaces more than its opener; deeper lines are content in the block.
    let fence_pattern = re!(r"^( *)(`{3,}|~{3,})");
    // CommonMark blank lines hold only spaces and tabs. Other white space, such as a no-break space, is paragraph content.
    let blank_line_pattern = re!(r"^[ \t]*$");
    // A bullet or ordered marker followed by white space, at any indentation so nested items count. The trailing space is required, so a
    // partial `-` or `1.` never matches before the model finishes the marker.
    let list_item_start_pattern = re!(r"^[ \t]*(?:[-*+]|\d{1,9}[.)])[ \t]");
    let mut open_fence: Option<OpenFence<'_>> = None;
    let mut boundary: Option<usize> = None;
    let mut line_start = 0;
    loop {
        let newline = text[line_start..].find('\n').map(|at| line_start + at);
        let line = text[line_start..newline.unwrap_or(text.len())].trim_end_matches([' ', '\t', '\r']);
        if open_fence.is_none() && line_start > 0 && list_item_start_pattern.test(line) {
            boundary = Some(line_start);
        }
        let Some(newline) = newline else {
            break;
        };
        if let Some(fence) = fence_pattern.exec(line) {
            let (indent, marker) = (fence.str(1).len(), fence.str(2));
            match &open_fence {
                None => open_fence = Some(OpenFence { marker, indent }),
                // CommonMark: a closing fence carries no info string.
                Some(open)
                    if marker.as_bytes().first() == open.marker.as_bytes().first()
                        && marker.len() >= open.marker.len()
                        && indent <= open.indent + 3
                        && line.len() == indent + marker.len() =>
                {
                    open_fence = None;
                    boundary = Some(newline + 1);
                }
                Some(_) => {}
            }
        } else if open_fence.is_none() && blank_line_pattern.test(line) && line_start > 0 {
            boundary = Some(newline + 1);
        }
        line_start = newline + 1;
    }
    let (ready, rest) = text.split_at(boundary.unwrap_or(0));
    BufferedTextSplit { ready, rest, open_fence: open_fence.is_some() }
}

/// Text worth appending as a message delta: more than white space, as JS's `trim` reads it.
pub fn has_renderable_text(value: Option<&str>) -> bool {
    value.is_some_and(|value| !str16::trim(value).is_empty())
}

/// The first `units` UTF-16 units of a longer text, one fewer when the cut would keep the high half of a surrogate pair, which is no
/// character.
pub fn head_of_text(value: &str, units: usize) -> Cow<'_, str> {
    let splits_pair = str16::char_code_at(value, units - 1).is_some_and(|last| (0xd800..=0xdbff).contains(&last));
    str16::slice(value, 0, if splits_pair { units - 1 } else { units } as i64)
}

/// T3's activity-detail cap, applied to every free-text field that reaches a row. `limit` counts UTF-16 units; `None` is 180.
pub fn truncate_detail(value: &str, limit: Option<usize>) -> String {
    let limit = limit.unwrap_or(180);
    if str16::len(value) > limit { format!("{}...", head_of_text(value, limit - 3)) } else { value.to_owned() }
}

#[cfg(test)]
#[path = "text_boundary_test.rs"]
mod text_boundary_test;
