//! Port of apps/daemon/src/mcp/result.ts
//!
//! Sizes, budgets and caps are `i64`: callers subtract from them, and a budget may go below zero.
use mcp_sdk::types::{CallToolResult, ContentBlock};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zod::ZodError;

/// Claude Code discards MCP results above ~25k tokens; stay well under (spec §4.5).
pub const MAX_RESULT_BYTES: i64 = 60_000;

/// A prefix of a text, and whether anything was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CappedText<'a> {
    pub text: &'a str,
    pub truncated: bool,
}

/// Cut `text` to at most `max_chars` characters, counted and cut in code points.
pub fn cap_text(text: &str, max_chars: i64) -> CappedText<'_> {
    todo!()
}

/// `text` in at most `max` code points, ending in "…" when cut.
pub fn clip_text(text: &str, max: i64) -> String {
    todo!()
}

/// The most of a caller's value (an id, a tool name, an item) a message quotes back, in code points.
pub const MAX_ECHO_CHARS: i64 = 100;

/// The most an error's message takes, in code points. A message quotes what the caller sent, and an error is not a result:
/// `ok()`'s cap never sees it, so a 2 MiB argument echoed back would make a 2 MiB error. The messages built to be long stay
/// under it for any input, so it never cuts their tail: an INVALID_ARGUMENT names at most five fields of ≤ 200 code points; a
/// todo refusal quotes at most 100 code points of the caller's, JSON-escaped, and lists at most 40 items of ≤ 70, 3 701 in all
/// at worst.
const MAX_ERROR_MESSAGE_CHARS: i64 = 4_000;

/// A value's size as a result, as [`ok`] measures it: its JSON text, in UTF-8 bytes.
pub fn result_bytes<T: Serialize + ?Sized>(value: &T) -> i64 {
    todo!()
}

/// A string's size inside a JSON result: escaped, UTF-8, without its quotes.
pub fn json_bytes(text: &str) -> i64 {
    todo!()
}

/// The longest prefix of `text` (never splitting a character) whose JSON size fits `budget` bytes.
pub fn fit_json_bytes(text: &str, budget: i64) -> CappedText<'_> {
    todo!()
}

/// How many leading bytes of `bytes` end on a UTF-8 character boundary: all of them, unless the last character is cut short, in
/// which case it is left out whole. Judged from the bytes present only (a lead byte announces its character's length), so a
/// reader can cut a window without the byte after it. Bytes that are not UTF-8 are not cut.
pub fn whole_utf8_length(bytes: &[u8]) -> usize {
    todo!()
}

/// A successful tool result: the object as text AND as `structured_content`, capped at [`MAX_RESULT_BYTES`]. Over it is the last
/// resort (every tool that can grow bounds itself first, so the note names none of their parameters). The text keeps the JSON's
/// leading bytes, cut on a character boundary, and ENDS with the note, where the model reads it; a cut object is no JSON, so
/// `structured_content` (always `Some`) keeps only `truncated` and the note.
pub fn ok(value: Map<String, Value>) -> CallToolResult {
    todo!()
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
    todo!()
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
    todo!()
}
