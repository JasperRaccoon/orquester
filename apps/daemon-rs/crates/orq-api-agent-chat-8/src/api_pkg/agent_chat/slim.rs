//! Port of packages/api/src/agent-chat/slim.ts
//!
//! Activity payload slimming. From T3 Code (MIT) `apps/server/src/orchestration/ActivityPayloadProjection.ts`.
//!
//! The full payload is persisted and this runs before anything goes on the wire, with one exception: a `tool.updated` row
//! is persisted already slimmed, because a streaming update's `data` carries the whole tool output accumulated so far, so
//! persisting it verbatim writes O(N²) bytes for one tool call. The matching `tool.completed` row persists the full
//! payload and is what `GET …/items/:itemId` reads.
//!
//! Rules the implementation owes:
//! - cap any string at [`SLIM_MAX_STRING_BYTES`] on the wire, and stamp `truncated: true` so the UI can offer "load full
//!   output";
//! - rebuild `payload.data` from an allow-list rather than truncating in place: the size is in the structure;
//! - an MCP tool call keeps `type, id, tool, server, status, arguments, appContext, error, durationMs` and nothing else,
//!   and its `result` is reduced to a one-line summary; but a row the ingestion marked as its own session tool's keeps
//!   `data.sessionTool` (its bare name, plus the fields of `SESSION_TOOL_REFERENCE_KEYS`), the same after a second slim;
//! - a completed MCP call whose app the adapter captured keeps `data.mcpApp`, only once it names the row's own server and
//!   tool, the same after a second slim;
//! - a Codex `image_generation` row keeps its stored image's reference, `data.imageRef`;
//! - tool text output is summarised to the first meaningful line, elided at 84 characters, or to `"N lines"` when there is
//!   no single renderable line;
//! - changed files are a path list, at most 12 entries and 4 levels deep;
//! - a payload whose top-level `status` is `completed` while its nested item status is `failed` or `declined` is
//!   re-stamped with the item status, so a failed tool never renders as a success.
//!
//! Only `payload.data` is rebuilt; every other top-level field survives untouched (bar the string cap). That is
//! load-bearing: the roster fold, the presentation resolver and the goal fold read the top level
//! of a SLIMMED payload.

use super::chat_images::{IMAGE_GENERATION_ITEM_TYPE, read_image_tool_reference};
use super::mcp_app::mcp_app_reference_of_activity_payload;
use indexmap::IndexSet;
use orq_api_1::api_pkg::agent_chat::session_tools::{SESSION_TOOL_REFERENCE_KEYS, project_session_tool_data};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Any string in an activity payload is capped at this many UTF-8 bytes on the wire (not UTF-16 units: a CJK string would
/// then be four times the stated cap).
pub const SLIM_MAX_STRING_BYTES: usize = 16 * 1024;

/// The prefix of at most [`SLIM_MAX_STRING_BYTES`] UTF-8 bytes, cut on a whole character, and an ellipsis; `None` when no
/// truncation is needed.
fn cap_utf8(value: &str) -> Option<String> {
    if value.len() <= SLIM_MAX_STRING_BYTES {
        return None;
    }
    let mut end = SLIM_MAX_STRING_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{}…", &value[..end]))
}

/// Tool text output is elided at this many UTF-16 units.
const SLIM_SUMMARY_ELIDE_CHARS: usize = 84;
const SLIM_MAX_CHANGED_FILES: usize = 12;
const SLIM_MAX_CHANGED_FILE_DEPTH: usize = 4;

/// Fields an MCP tool call keeps.
const MCP_ITEM_KEPT_FIELDS: [&str; 9] = ["type", "id", "tool", "server", "status", "arguments", "appContext", "error", "durationMs"];

/// How deep the string cap walks before it gives up and drops the branch.
const MAX_CAP_DEPTH: usize = 12;

/// `value` trimmed, or `None` when it is not a string or is blank.
pub fn as_trimmed_string(value: Option<&Value>) -> Option<&str> {
    Some(rt::str16::trim(value?.as_str()?)).filter(|trimmed| !trimmed.is_empty())
}

/// `{ content }`.
fn content_of(summary: String) -> Map<String, Value> {
    Map::from_iter([("content".to_owned(), Value::String(summary))])
}

/// Copies `key` as it is, when it is there.
fn keep(target: &mut Map<String, Value>, source: &Map<String, Value>, key: &str) {
    if let Some(value) = source.get(key) {
        target.insert(key.to_owned(), value.clone());
    }
}

/// Summarise tool text output to its first meaningful line, elided at [`SLIM_SUMMARY_ELIDE_CHARS`] on a whole character, or
/// `"N lines"` when no single line is renderable.
fn summarize_tool_text_output(value: &str) -> Option<String> {
    let mut meaningful_line_count = 0;
    for line in value.split('\n') {
        let line = rt::re!(r"\s+", "g").replace(line, " ");
        let line = rt::str16::trim(&line);
        if line.is_empty() {
            continue;
        }
        meaningful_line_count += 1;
        if line != "```" {
            return Some(if rt::str16::len(line) <= SLIM_SUMMARY_ELIDE_CHARS {
                line.to_owned()
            } else {
                format!("{}…", rt::str16::trim_end(&line[..rt::str16::byte_index(line, SLIM_SUMMARY_ELIDE_CHARS - 1)]))
            });
        }
    }
    (meaningful_line_count > 1).then(|| format!("{meaningful_line_count} lines"))
}

fn collect_changed_files(value: &Value, target: &mut IndexSet<String>, depth: usize) {
    if depth > SLIM_MAX_CHANGED_FILE_DEPTH || target.len() >= SLIM_MAX_CHANGED_FILES {
        return;
    }
    match value {
        Value::Array(entries) => {
            for entry in entries {
                collect_changed_files(entry, target, depth + 1);
                if target.len() >= SLIM_MAX_CHANGED_FILES {
                    return;
                }
            }
        }
        // One record may add all its own paths, so a list can end a few past the cap.
        Value::Object(record) => {
            for key in ["path", "filePath", "relativePath", "filename", "newPath", "oldPath"] {
                if let Some(path) = as_trimmed_string(record.get(key)) {
                    target.insert(path.to_owned());
                }
            }
            for nested_key in ["item", "result", "input", "data", "changes", "files", "edits", "patch", "patches", "operations"] {
                let Some(nested) = record.get(nested_key) else { continue };
                collect_changed_files(nested, target, depth + 1);
                if target.len() >= SLIM_MAX_CHANGED_FILES {
                    return;
                }
            }
        }
        _ => {}
    }
}

/// Pull renderable text out of an MCP tool result: a Codex-style `{content: [{type: "text", text}, …]}` record, or a raw
/// Claude `tool_result` block whose `content` is a string or a block array.
fn extract_mcp_result_text(result: &Value) -> Option<Cow<'_, str>> {
    let Some(record) = result.as_object() else { return result.as_str().map(Cow::Borrowed) };
    match record.get("content")? {
        Value::String(content) => Some(Cow::Borrowed(content)),
        Value::Array(entries) => {
            let text = |entry: &'_ Value| rt::json::get_str(entry, &["text"]).filter(|text| !rt::str16::trim(text).is_empty()).map(str::to_owned);
            let texts: Vec<String> = entries.iter().filter_map(text).collect();
            (!texts.is_empty()).then(|| Cow::Owned(texts.join("\n")))
        }
        _ => None,
    }
}

fn summarize_mcp_result(result: Option<&Value>) -> Option<Map<String, Value>> {
    summarize_tool_text_output(&extract_mcp_result_text(result?)?).map(content_of)
}

fn project_command_data(data: &Map<String, Value>) -> Option<Map<String, Value>> {
    let item = rt::json::record(data.get("item"))?;

    let mut projected_item = Map::new();
    keep(&mut projected_item, item, "command");

    if let Some(summary) = as_trimmed_string(item.get("aggregatedOutput")).and_then(summarize_tool_text_output) {
        projected_item.insert("aggregatedOutput".to_owned(), summary.into());
    }

    if let Some(command) = rt::json::record(item.get("input")).and_then(|input| input.get("command")) {
        projected_item.insert("input".to_owned(), Map::from_iter([("command".to_owned(), command.clone())]).into());
    }

    if let Some(result) = rt::json::record(item.get("result")) {
        let mut projected_result = Map::new();
        keep(&mut projected_result, result, "command");
        if let Some(summary) = as_trimmed_string(result.get("content")).and_then(summarize_tool_text_output) {
            projected_result.insert("content".to_owned(), summary.into());
        }
        if !projected_result.is_empty() {
            projected_item.insert("result".to_owned(), projected_result.into());
        }
    }

    (!projected_item.is_empty()).then_some(projected_item)
}

fn project_command_value(data: &Map<String, Value>) -> Option<&Value> {
    data.get("command")
        .or_else(|| rt::json::record(data.get("input"))?.get("command"))
        .or_else(|| rt::json::record(rt::json::record(data.get("state"))?.get("input"))?.get("command"))
}

fn project_mcp_tool_call_data(data: &Map<String, Value>) -> Map<String, Value> {
    let mut projected = Map::new();

    let item = rt::json::record(data.get("item"));
    if let Some(item) = item {
        let mut projected_item = Map::new();
        for key in MCP_ITEM_KEPT_FIELDS {
            keep(&mut projected_item, item, key);
        }
        if let Some(result) = summarize_mcp_result(item.get("result")) {
            projected_item.insert("result".to_owned(), result.into());
        }
        projected.insert("item".to_owned(), projected_item.into());
    }

    keep(&mut projected, data, "toolName");
    keep(&mut projected, data, "input");
    if let Some(result) = summarize_mcp_result(data.get("result").filter(|_| item.is_none())) {
        projected.insert("result".to_owned(), result.into());
    }
    keep(&mut projected, data, "toolCallId");
    keep(&mut projected, data, "kind");
    // The adapter's word on whose server the call went to (Codex): the slim row's app decision (`mcp_app`) reads it, as the
    // full row's did.
    if let Some(ours @ Value::Bool(_)) = data.get("sessionToolsServer") {
        projected.insert("sessionToolsServer".to_owned(), ours.clone());
    }
    // A session tool's name and the reference fields its UI renders from (`session_tools`), in one place for every
    // provider's result layout; a row slimmed before keeps what it kept.
    if let Some(session_tool) = project_session_tool_data(data, SESSION_TOOL_REFERENCE_KEYS) {
        projected.insert("sessionTool".to_owned(), rt::json::to_value(&session_tool));
    }

    projected
}

fn project_raw_output(value: Option<&Value>) -> Option<Map<String, Value>> {
    if let Some(direct) = as_trimmed_string(value) {
        return summarize_tool_text_output(direct).map(content_of);
    }

    let raw_output = rt::json::record(value)?;

    if let Some(total_files @ Value::Number(_)) = raw_output.get("totalFiles") {
        let mut projected = Map::from_iter([("totalFiles".to_owned(), total_files.clone())]);
        if raw_output.get("truncated") == Some(&Value::Bool(true)) {
            projected.insert("truncated".to_owned(), true.into());
        }
        return Some(projected);
    }

    // The first stream with any text decides.
    let text = ["content", "stdout", "stderr"].into_iter().find_map(|key| as_trimmed_string(raw_output.get(key)))?;
    summarize_tool_text_output(text).map(content_of)
}

/// ACP content blocks (`[{type: "content", content: {type: "text", text}}]`).
fn project_acp_content(value: Option<&Value>) -> Option<Map<String, Value>> {
    let is = |value: &Value, of_type: &str| rt::json::get_str(value, &["type"]) == Some(of_type);
    let text = |entry: &Value| {
        let content = entry.get("content").filter(|content| is(entry, "content") && is(content, "text"))?;
        as_trimmed_string(content.get("text")).map(str::to_owned)
    };
    let texts: Vec<String> = value?.as_array()?.iter().filter_map(text).collect();
    summarize_tool_text_output(&texts.join("\n")).map(content_of)
}

/// The string cap. Walks the value and truncates any string longer than [`SLIM_MAX_STRING_BYTES`]; `None` when nothing
/// needed capping, so a snapshot of small rows costs no allocation. Flags `truncated` so the caller can stamp the payload
/// once rather than once per nested string.
fn cap_strings(value: &Value, truncated: &mut bool, depth: usize) -> Option<Value> {
    let is_array = match value {
        Value::String(text) => {
            let capped = cap_utf8(text)?;
            *truncated = true;
            return Some(Value::String(capped));
        }
        Value::Array(_) => true,
        Value::Object(_) => false,
        _ => return None,
    };
    if depth >= MAX_CAP_DEPTH {
        *truncated = true;
        return Some(if is_array { Value::Array(Vec::new()) } else { Value::Object(Map::new()) });
    }
    if let Value::Array(entries) = value {
        let mut next: Option<Vec<Value>> = None;
        for (at, entry) in entries.iter().enumerate() {
            let capped = cap_strings(entry, truncated, depth + 1);
            if capped.is_some() || next.is_some() {
                next.get_or_insert_with(|| entries.iter().take(at).cloned().collect()).push(capped.unwrap_or_else(|| entry.clone()));
            }
        }
        return next.map(Value::Array);
    }
    let mut next: Option<Map<String, Value>> = None;
    for (key, entry) in value.as_object()? {
        if let Some(capped) = cap_strings(entry, truncated, depth + 1) {
            next.get_or_insert_with(|| value.as_object().cloned().unwrap_or_default()).insert(key.clone(), capped);
        }
    }
    next.map(Value::Object)
}

/// The single choke point every read passes through. `Cow::Borrowed` is TS's "the same reference": nothing needed
/// slimming, and the caller keeps its row.
pub fn slim_activity_payload(payload: &Value) -> Cow<'_, Value> {
    let mut truncated = false;
    let Some(record) = payload.as_object() else {
        return cap_strings(payload, &mut truncated, 0).map_or(Cow::Borrowed(payload), Cow::Owned);
    };
    let Some((data_value, data)) = record.get("data").and_then(|value| Some((value, value.as_object()?))) else {
        // No item to read a status from either, so there is nothing to re-stamp.
        return match cap_strings(payload, &mut truncated, 0) {
            Some(capped) => Cow::Owned(stamped(capped)),
            None => Cow::Borrowed(payload),
        };
    };
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    let item_type = text("itemType");

    // A failed tool must never render as a success.
    let item_status = rt::json::record(data.get("item"))
        .and_then(|item| item.get("status"))
        .filter(|status| text("status") == Some("completed") && (*status == "failed" || *status == "declined"));

    let mut changed_files = IndexSet::new();
    collect_changed_files(data_value, &mut changed_files, 0);

    // `same`: the keys of `data` the projection holds unchanged. A value rebuilt into a fresh object (a summarised result, a
    // `{command}` projection) counts as dropped, which is exactly what it is.
    let mut same: Vec<&str>;
    let mut projected_data;
    if item_type == Some("mcp_tool_call") {
        projected_data = project_mcp_tool_call_data(data);
        same = vec!["toolName", "input", "toolCallId", "kind"];
        if data.get("sessionToolsServer").is_some_and(Value::is_boolean) {
            same.push("sessionToolsServer");
        }
    } else {
        projected_data = Map::new();
        if let Some(item) = project_command_data(data) {
            projected_data.insert("item".to_owned(), item.into());
        }
        if let Some(command) = project_command_value(data) {
            projected_data.insert("command".to_owned(), command.clone());
        }
        keep(&mut projected_data, data, "toolCallId");
        keep(&mut projected_data, data, "kind");
        keep(&mut projected_data, data, "toolName");
        let raw_output = project_raw_output(data.get("rawOutput"))
            .or_else(|| project_acp_content(data.get("content")))
            .or_else(|| summarize_mcp_result(data.get("result").filter(|_| item_type == Some("command_execution"))));
        if let Some(raw_output) = raw_output {
            projected_data.insert("rawOutput".to_owned(), raw_output.into());
        }
        same = vec!["command", "toolCallId", "kind", "toolName"];
    }

    // MCP Apps: the app a call produced, kept whole so the timeline frames it from the slim row. Checked
    // against the call's own server and tool here, on the full row, where that identity still is.
    if let Some(mcp_app) = mcp_app_reference_of_activity_payload(payload) {
        projected_data.insert("mcpApp".to_owned(), rt::json::to_value(&mcp_app));
    }

    // Codex's own image (`chat_images`): the stored image's reference, kept as it is so the timeline shows the image from
    // the slim row.
    if let Some(image_ref) = data.get("imageRef").filter(|image_ref| item_type == Some(IMAGE_GENERATION_ITEM_TYPE) && read_image_tool_reference(image_ref).is_some()) {
        projected_data.insert("imageRef".to_owned(), image_ref.clone());
        same.push("imageRef");
    }

    // `truncated` is a promise the reader can act on: it means `GET …/items/:itemId` really does hold more than this row.
    truncated = data.keys().any(|key| !same.contains(&key.as_str()));

    let mut projected_data = Some(projected_data);
    let mut next = Map::with_capacity(record.len() + 2);
    for (key, entry) in record {
        let entry = match key.as_str() {
            "data" => projected_data.take().unwrap_or_default().into(),
            "status" => item_status.unwrap_or(entry).clone(),
            _ => entry.clone(),
        };
        next.insert(key.clone(), entry);
    }
    if !changed_files.is_empty() {
        // Promoted to the top level: `changedFiles` is one of the fields the presentation resolver reads.
        next.insert("changedFiles".to_owned(), changed_files.into_iter().collect());
    }

    let next = Value::Object(next);
    let capped = cap_strings(&next, &mut truncated, 0).unwrap_or(next);
    Cow::Owned(if truncated { stamped(capped) } else { capped })
}

/// `{ ...payload, truncated: true }`.
fn stamped(mut payload: Value) -> Value {
    if let Some(record) = payload.as_object_mut() {
        record.insert("truncated".to_owned(), true.into());
    }
    payload
}

#[cfg(test)]
#[path = "slim_test.rs"]
mod slim_test;

#[cfg(test)]
#[path = "html_render_test.rs"]
mod html_render_test;

#[cfg(test)]
#[path = "session_tools_test.rs"]
mod session_tools_test;
