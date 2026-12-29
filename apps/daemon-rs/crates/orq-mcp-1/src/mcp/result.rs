//! Port of apps/daemon/src/mcp/result.ts
//!
//! Sizes, budgets and caps are `i64`: callers subtract from them, and a budget may go below zero.
use super::errors::ToolError;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_api_agent_chat_13::api_pkg::agent_chat::utf8_sequence_length;
use orq_config_3::config_pkg::fs::FsSandboxError;
use rt::{buffer, console, json, re};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zod::ZodError;

/// Claude Code discards MCP results above ~25k tokens; stay well under.
pub const MAX_RESULT_BYTES: i64 = 60_000;

pub use orq_api_agent_chat_13::api_pkg::agent_chat::{CappedText, cap_code_points as cap_text};

/// `text` in at most `max` code points, ending in "…" when cut.
pub fn clip_text(text: &str, max: i64) -> String {
    if cap_text(text, max).truncated { format!("{}…", cap_text(text, max - 1).text) } else { text.into() }
}

/// The most of a caller's value (an id, a tool name, an item) a message quotes back, in code points.
pub const MAX_ECHO_CHARS: i64 = 100;

/// A caller's value (a list id, an item's text) as a refusal quotes it: capped, quoted and escaped onto one line. The cap is in code
/// points and comes BEFORE the escaping, so a control character costs six characters: a quote is at most 602.
pub fn quoted(text: &str) -> String {
    json::quote(&clip_text(text, MAX_ECHO_CHARS))
}

/// The most an error's message takes, in code points. A message quotes what the caller sent, and an error is not a result:
/// `ok()`'s cap never sees it, so a 2 MiB argument echoed back would make a 2 MiB error. The messages built to be long stay
/// under it for any input, so it never cuts their tail: an INVALID_ARGUMENT names at most five fields of ≤ 200 code points; a
/// todo refusal quotes at most 100 code points of the caller's, JSON-escaped, and lists at most 40 items of ≤ 70, 3 701 in all
/// at worst.
const MAX_ERROR_MESSAGE_CHARS: i64 = 4_000;

/// A value's size as a result, as [`ok`] measures it: its JSON text, in UTF-8 bytes.
pub fn result_bytes<T: Serialize + ?Sized>(value: &T) -> i64 {
    json::stringify(value).len() as i64
}

/// A string's size inside a JSON result: escaped, UTF-8, without its quotes.
pub fn json_bytes(text: &str) -> i64 {
    json::quote(text).len() as i64 - 2
}

/// How many of the first `rows` fit `budget` bytes of a JSON list, its brackets not counted.
pub fn fitting_rows<T: Serialize>(rows: &[T], budget: i64) -> usize {
    let mut used = 0;
    for (kept, row) in rows.iter().enumerate() {
        used += result_bytes(row) + i64::from(kept > 0); // the separating comma
        if used > budget {
            return kept;
        }
    }
    rows.len()
}

/// `result` with `result[key]` = the longest prefix of `rows` that keeps it under the budget (TS default: `MAX_RESULT_BYTES - 4_000`); says how
/// many it left out (`truncated`, `omitted`, and `note` when there is one).
pub fn fit_rows<T: Serialize>(mut result: Map<String, Value>, key: &str, rows: &[T], note: Option<&str>, budget: i64) -> Map<String, Value> {
    json::set(&mut result, key, rows);
    if result_bytes(&result) <= budget {
        return result;
    }
    let mut place = |n: usize| {
        json::set(&mut result, key, &rows[..n]);
        json::set(&mut result, "truncated", true);
        json::set(&mut result, "omitted", rows.len() - n);
        if let Some(note) = note {
            json::set(&mut result, "note", note);
        }
        result_bytes(&result)
    };
    let (mut lo, mut hi) = (0, rows.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if place(mid) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    place(lo);
    result
}

/// The longest prefix of `text` (never splitting a character) whose JSON size fits `budget` bytes.
pub fn fit_json_bytes(text: &str, budget: i64) -> CappedText<'_> {
    if json_bytes(text) <= budget {
        return CappedText { text, truncated: false };
    }
    // Every character costs at least one byte, so the answer is at most `budget` characters long.
    let mut lo = 0;
    let mut hi = budget.max(0);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if json_bytes(cap_text(text, mid).text) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    CappedText { text: cap_text(text, lo).text, truncated: true }
}

/// How many leading bytes of `bytes` end on a UTF-8 character boundary: all of them, unless the last character is cut short, in
/// which case it is left out whole. Judged from the bytes present only (a lead byte announces its character's length), so a
/// reader can cut a window without the byte after it. Bytes that are not UTF-8 are not cut.
pub fn whole_utf8_length(bytes: &[u8]) -> usize {
    let n = bytes.len();
    // The last character's lead byte is at most 3 continuation bytes (10xxxxxx) back.
    for (i, &b) in bytes.iter().enumerate().rev().take(4) {
        if b & 0xc0 == 0x80 {
            continue;
        }
        return if i + utf8_sequence_length(b) <= n { n } else { i };
    }
    n
}

/// The cap as the notes spell it: "60 000".
fn cap_label() -> String {
    re!(r"\B(?=(\d{3})+(?!\d))", "g").replace(&MAX_RESULT_BYTES.to_string(), " ")
}

/// A successful tool result: the object as text AND as `structured_content`, capped at [`MAX_RESULT_BYTES`]. Over it is the last
/// resort (every tool that can grow bounds itself first, so the note names none of their parameters). The text keeps the JSON's
/// leading bytes, cut on a character boundary, and ENDS with the note, where the model reads it; a cut object is no JSON, so
/// `structured_content` (always `Some`) keeps only `truncated` and the note.
pub fn ok(value: Map<String, Value>) -> CallToolResult {
    let text = json::stringify(&value);
    let size = text.len() as i64;
    if size <= MAX_RESULT_BYTES {
        return CallToolResult { structured_content: Some(value), ..CallToolResult::text(text) };
    }
    let over = size - MAX_RESULT_BYTES;
    let label = cap_label();
    let marker = format!("… [truncated: {over} bytes over the {label}-byte cap]");
    let head = &text.as_bytes()[..MAX_RESULT_BYTES as usize - marker.len()];
    let head = buffer::to_utf8(&head[..whole_utf8_length(head)]);
    let mut structured = Map::new();
    structured.insert("truncated".into(), true.into());
    let note = format!("The result was {over} bytes over the {label}-byte cap and was cut; narrow the request.");
    structured.insert("truncationNote".into(), note.into());
    CallToolResult { structured_content: Some(structured), ..CallToolResult::text(format!("{head}{marker}")) }
}

/// The todo store's refusal (`../todos.ts` `TodoError`), recognised by shape: this module is reachable from the catalog the
/// agent host loads, which must not pull the daemon's todo store in. Its `status`.
fn todo_error_status(err: &rt::Error) -> Option<f64> {
    if err.name() == "TodoError" { err.prop("status").and_then(Value::as_f64) } else { None }
}

/// [`SafeToolError::structured_content`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SafeToolErrorContent {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::present")]
    pub detail: Option<Value>,
}

/// What [`to_safe_tool_error`] answers; `.into()` is the [`CallToolResult`] to send.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SafeToolError {
    /// One text block: `<code>: <message>`.
    pub content: [ContentBlock; 1],
    pub structured_content: SafeToolErrorContent,
    /// Always true.
    pub is_error: bool,
}

impl SafeToolError {
    /// `content[0].text`.
    pub fn text(&self) -> &str {
        self.content[0].as_text().unwrap_or_default()
    }
}

impl From<SafeToolError> for CallToolResult {
    fn from(error: SafeToolError) -> Self {
        let SafeToolErrorContent { code, message, detail } = error.structured_content;
        let mut structured = Map::new();
        structured.insert("code".into(), code.into());
        structured.insert("message".into(), message.into());
        if let Some(detail) = detail {
            structured.insert("detail".into(), detail);
        }
        Self { content: error.content.into(), structured_content: Some(structured), is_error: Some(error.is_error), ..Self::default() }
    }
}

/// Map any thrown error to an `is_error` result with a SAFE message (no path or stack leak), capped at
/// `MAX_ERROR_MESSAGE_CHARS` whatever it quotes. The todo store's `TodoError` is recognised by its `name` and numeric `status`
/// property. An unexpected error is logged, never returned.
pub fn to_safe_tool_error(err: &rt::Error) -> SafeToolError {
    let mut code = "INTERNAL".to_string();
    let mut message = "Internal error handling the tool call.".to_string();
    let mut detail = None;
    if let Some(error) = err.downcast_ref::<ToolError>() {
        ToolError { code, message, detail } = error.clone();
    } else if err.is::<FsSandboxError>() {
        code = "PATH_NOT_ALLOWED".into();
        message = "Path is not allowed (outside the sandbox).".into();
    } else if let Some(status) = todo_error_status(err) {
        // The todo store's own messages ("todo not found", "invalid scope") carry no path or stack.
        code = if status == 404.0 {
            "NOT_FOUND"
        } else if status == 409.0 {
            "CONFLICT"
        } else if status == 503.0 {
            "UNAVAILABLE"
        } else {
            "INVALID_ARGUMENT"
        }
        .into();
        message = err.message().into();
    } else {
        console::error(&format!("[mcp] unexpected tool error {err:?}"));
    }
    message = clip_text(&message, MAX_ERROR_MESSAGE_CHARS);
    SafeToolError {
        content: [ContentBlock::text(format!("{code}: {message}"))],
        structured_content: SafeToolErrorContent { code, message, detail },
        is_error: true,
    }
}

/// How many refused fields an INVALID_ARGUMENT names before "…".
const MAX_NAMED_ISSUES: usize = 5;
/// The most one refused field's text takes, and the most its path takes within it. zod's words can echo the caller's input (the
/// value an enum received, a strict object's unknown keys, a record's key in the path), and a 2 MiB value must not make a 2 MiB
/// error. The path is cut on its own, so the reason after it still shows.
const MAX_ISSUE_CHARS: i64 = 200;
const MAX_ISSUE_PATH_CHARS: i64 = 100;

/// The one line an argument the schema refuses answers with: each bad field and why, as zod words it, each capped.
pub fn argument_problems(tool_name: &str, error: &ZodError) -> String {
    let one_line = |text: &str| re!(r"\s+", "g").replace(text, " ");
    let named: Vec<String> = error
        .issues
        .iter()
        .take(MAX_NAMED_ISSUES)
        .map(|issue| {
            let path = if issue.path.is_empty() {
                "arguments".to_string()
            } else {
                clip_text(&one_line(&issue.path_join(".")), MAX_ISSUE_PATH_CHARS)
            };
            clip_text(&one_line(&format!("{path}: {}", issue.message)), MAX_ISSUE_CHARS)
        })
        .collect();
    let more = if error.issues.len() > MAX_NAMED_ISSUES { "; …" } else { "" };
    format!("Invalid arguments for {tool_name}: {}{more}.", named.join("; "))
}
