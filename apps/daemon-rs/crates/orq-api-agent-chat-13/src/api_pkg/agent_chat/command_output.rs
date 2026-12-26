//! Port of packages/api/src/agent-chat/command-output.ts
//!
//! What a command row shows under its label: one rule for the GUI's timeline and the MCP's `read_transcript`.
//!
//! A `command_execution` row's `detail` is the line its provider chose, and for some providers that line is the command again:
//! Grok's ACP tool call repeats the command there (ingestion cuts a long one short with "...") and carries what it printed in
//! `rawOutput` or in ACP `content` blocks. So a command row shows the output its provider data carries whenever `detail` says
//! less (it is empty, it repeats the row's title, or, on a call whose data says it executes, it repeats the command), and no
//! detail at all when it only echoes the command and no output has arrived. Otherwise the provider's `detail` stands.
//!
//! The output read here is the one the wire carries: on every read path `slim_activity_payload` has cut it to a one-line
//! preview, and `GET …/items/:itemId` holds the whole of it. [`command_output_text`] reads the WHOLE output out of the
//! unslimmed item, from the one list of places the preview reads, in its order.

use rt::{json, str16};
use serde_json::{Map, Value};

fn as_trimmed_string(value: Option<&Value>) -> Option<&str> {
    Some(str16::trim(value?.as_str()?)).filter(|trimmed| !trimmed.is_empty())
}

/// `record?.key`.
fn field<'v>(record: Option<&'v Map<String, Value>>, key: &str) -> Option<&'v Value> {
    record?.get(key)
}

/// The output's pieces, as the provider wrote them: the non-blank strings of the first place that has one. A blank piece (a
/// stream that printed only whitespace) is no output, and a value that is not a string is never text.
///
/// `places` is the ONE list of where a command's provider data carries its output, in the order they are read, each as the
/// pieces it holds: the row's preview and the whole output both read it. The whole output is the first place in the UNSLIMMED
/// item; the preview reads the slimmed payload, whose allow-list rebuild may leave a different place first (Grok's: the
/// unslimmed item's `rawOutput.output_for_prompt`, where the wire keeps only the ACP blocks' summary, as `rawOutput.content`),
/// so the whole output is usually, not always, the text the preview was cut from.
fn output_pieces(data: Option<&Map<String, Value>>) -> Option<Vec<&str>> {
    let item = json::record(field(data, "item"));
    let raw = json::record(field(data, "rawOutput"));
    let is_content = |block: &'_ Value| json::get_str(block, &["type"]) == Some("content");
    let blocks: Vec<Option<&Value>> = field(data, "content")
        .and_then(Value::as_array)
        .map(|blocks| blocks.iter().filter(|block| is_content(block)).map(|block| field(json::record(block.get("content")), "text")).collect())
        .unwrap_or_default();
    let places: [&[Option<&Value>]; 10] = [
        // Codex's.
        &[field(item, "aggregatedOutput")],
        &[field(json::record(field(item, "result")), "content")],
        &[field(data, "rawOutput")],
        // The shape the wire's slimming leaves.
        &[field(raw, "content")],
        &[field(raw, "stdout"), field(raw, "stderr")],
        &[field(raw, "output")],
        // Grok's.
        &[field(raw, "output_for_prompt")],
        // ACP `content` blocks, a piece each.
        &blocks,
        &[field(json::record(field(data, "result")), "content")],
        &[field(data, "result")],
    ];
    places.into_iter().find_map(|place| {
        let pieces: Vec<&str> =
            place.iter().filter(|piece| as_trimmed_string(**piece).is_some()).filter_map(|piece| piece.and_then(Value::as_str)).collect();
        (!pieces.is_empty()).then_some(pieces)
    })
}

/// What the row shows of the output: each piece trimmed, one piece per line. On the wire each piece is already the slimmer's
/// one-line summary.
fn command_output_preview(data: Option<&Map<String, Value>>) -> Option<String> {
    Some(output_pieces(data)?.into_iter().map(str16::trim).collect::<Vec<_>>().join("\n"))
}

/// A command's output as its item stores it ([`stored_command_output`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCommandOutput {
    pub text: String,
    /// Whether `text` is all of the output.
    pub whole: bool,
}

/// The WHOLE output a command's provider data carries, as the provider wrote it: nothing trimmed. A place of several pieces
/// (`stdout` then `stderr`; ACP content blocks) starts each piece on a line of its own: a newline goes between two pieces only
/// where the first does not already end with one. `None` when the data (absent or not) carries no output.
///
/// Read it from the UNSLIMMED item: on the wire the output is already cut to its preview. Output the provider only streamed is
/// in no item's data at all: `GET …/items/:itemId/output` joins its chunks instead.
pub fn command_output_text(data: Option<&Value>) -> Option<String> {
    let mut text = String::new();
    for (at, piece) in output_pieces(json::record(data))?.into_iter().enumerate() {
        if at > 0 && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(piece);
    }
    Some(text)
}

/// A command's output as its ITEM stores it (`GET …/items/:itemId`, the unslimmed read), and whether that is all of it.
///
/// - An item stored whole holds its output whole: `whole: true`.
/// - A COMPLETION stored cut (`payload.truncated`) holds only part of its output: `whole: false`. A reader asks the call's
///   streamed output first, which the host joins whole, and answers the kept part only when that comes back empty, saying it is
///   only part of the output.
/// - An UPDATE stored cut holds no part of it: ingestion persists every `tool.updated` already slimmed, its data a one-line
///   preview that is never labelled as the output. `None`, as for an item that is no command's, or whose data carries no output.
pub fn stored_command_output(activity_kind: &str, payload: &Value) -> Option<StoredCommandOutput> {
    let record = payload.as_object()?;
    if record.get("itemType").and_then(Value::as_str) != Some("command_execution") {
        return None;
    }
    let text = command_output_text(record.get("data"))?;
    if record.get("truncated") != Some(&Value::Bool(true)) {
        return Some(StoredCommandOutput { text, whole: true });
    }
    (activity_kind == "tool.completed").then_some(StoredCommandOutput { text, whole: false })
}

/// A `detail` that only repeats the command: the command itself, or a head of it cut short with "..." (ingestion's cut) or "…".
fn repeats_command_preview(detail: Option<&str>, command: Option<&str>) -> bool {
    let (Some(detail), Some(command)) = (detail, command) else { return false };
    detail == command
        || detail
            .strip_suffix("...")
            .or_else(|| detail.strip_suffix('…'))
            .is_some_and(|prefix| !prefix.is_empty() && command.starts_with(prefix))
}

/// The `options` of [`command_display_detail`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandDisplayDetailOptions<'a> {
    /// The detail the caller kept, as it is; `None` reads as an empty detail.
    pub detail: Option<&'a str>,
}

/// The detail a row shows for this activity payload: for a `command_execution` payload the module's rule, for any other the
/// row's `detail` as it is.
///
/// The row's `detail` is the payload's own, trimmed, unless `options` names the one the caller kept. The command is the
/// payload's `command`, else its data's; an echo counts only on a call whose data says it executes (`data.kind`, ACP's
/// `execute`).
pub fn command_display_detail(payload: &Value, options: Option<CommandDisplayDetailOptions<'_>>) -> Option<String> {
    let record = payload.as_object();
    let data = json::record(field(record, "data"));
    let detail = match options {
        Some(options) => options.detail,
        None => as_trimmed_string(field(record, "detail")),
    };
    let command = as_trimmed_string(field(record, "command")).or_else(|| as_trimmed_string(field(data, "command")));
    let is_command = field(record, "itemType").and_then(Value::as_str) == Some("command_execution");
    let command_echo = is_command
        && repeats_command_preview(detail, command)
        && as_trimmed_string(field(data, "kind")).is_some_and(|kind| kind.to_lowercase() == "execute");
    if is_command
        && (detail.is_none() || command_echo || detail == as_trimmed_string(field(record, "title")))
        && let Some(output) = command_output_preview(data)
    {
        return Some(output);
    }
    if command_echo { None } else { detail.map(str::to_owned) }
}

#[cfg(test)]
#[path = "command_output_test.rs"]
mod command_output_test;
