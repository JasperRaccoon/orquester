//! Port of apps/daemon/src/agent-host/adapters/grok/tool-output.ts
//!
//! Grok adapter: tool-call bounding, coalescing and kind normalisation (spec §4.5 Grok "Tool output must be bounded and coalesced
//! or it floods the bus"). Ported from T3 Code (MIT): `apps/server/src/provider/acp/AcpRuntimeModel.ts`.
//!
//! Grok resends the **whole accumulated output** on every `tool_call_update` (`03b-bash-output-accumulation.ndjson`): in
//! `content[]`, in `rawOutput.output_for_prompt` (cumulative text) and in `rawOutput.output`, a **byte array** that grows without
//! bound on a chatty command and would otherwise be copied verbatim into every event.
//!
//! JavaScript's `===` on `content` and `rawOutput` is part of the protocol here, so both are shared as `Rc<Value>`: "the same
//! reference" is the same `Rc`. Keep the `Rc` a call's track holds when a frame repeats nothing, and make a new one for what a
//! frame brings.
use orq_api_agent_chat_13::api_pkg::agent_chat::{CanonicalRequestType, ToolLifecycleItemType};
use rt::{json, str16};
use serde_json::{Map, Value};
use std::rc::Rc;

/// Bounded output keeps the LAST this-many characters.
const TOOL_CALL_CONTENT_MAX_CHARS: usize = 8_000;
const TOOL_CALL_CONTENT_TRUNCATION_MARKER: &str = "[Earlier output truncated]\n\n";
/// A byte array in `rawOutput` keeps its last this-many entries.
const TOOL_CALL_RAW_BYTES_MAX: usize = 4_096;

/// `rawOutput` fields holding accumulated TEXT. T3's four (`content`, `stdout`, `stderr`, `output`), plus the ones Grok actually uses.
const RAW_OUTPUT_TEXT_FIELDS: [&str; 9] = [
    "content",
    "content_concise",
    "stdout",
    "stderr",
    "output",
    "output_for_prompt",
    "tool_output_for_prompt",
    "tool_output_for_prompt_concise",
    "raw_output",
];

/// Fields holding an accumulated byte array.
const RAW_OUTPUT_BYTE_FIELDS: [&str; 3] = ["output", "stdout", "stderr"];

/// ≤ the cap passes through unchanged; otherwise keep the **tail** and prepend the marker. The tail, not the head: a
/// `tool_call_update` routinely omits `kind`, so a redrawing progress bar is indistinguishable from real output and the end is the
/// useful part. `None` when the text stays as it is, which includes a text that already is a bounded one.
fn bound_tool_output_text(text: &str) -> Option<String> {
    if str16::len(text) <= TOOL_CALL_CONTENT_MAX_CHARS {
        return None;
    }
    let bounded = format!("{TOOL_CALL_CONTENT_TRUNCATION_MARKER}{}", str16::slice_from(text, -(TOOL_CALL_CONTENT_MAX_CHARS as i64)));
    (bounded != text).then_some(bounded)
}

/// The bounded copy of a `rawOutput` object, `None` when nothing changed.
fn bound_raw_object(source: &Map<String, Value>) -> Option<Map<String, Value>> {
    let mut changed = false;
    let mut next = Map::new();
    for (key, value) in source {
        let bounded = match value {
            Value::String(text) if RAW_OUTPUT_TEXT_FIELDS.contains(&key.as_str()) => bound_tool_output_text(text).map(Value::String),
            Value::Array(bytes) if RAW_OUTPUT_BYTE_FIELDS.contains(&key.as_str()) && bytes.len() > TOOL_CALL_RAW_BYTES_MAX => {
                Some(Value::Array(bytes[bytes.len() - TOOL_CALL_RAW_BYTES_MAX..].to_vec()))
            }
            // One level down: Grok nests its real payload under a discriminated key (`{"type":"ReadFile","FileContent":{content,…}}`),
            // so a top-level-only walk would bound nothing on a read.
            Value::Object(nested) => bound_raw_object(nested).map(Value::Object),
            _ => None,
        };
        changed |= bounded.is_some();
        next.insert(key.clone(), bounded.unwrap_or_else(|| value.clone()));
    }
    changed.then_some(next)
}

/// The text of one `content[]` entry of type `content`.
fn content_entry_text(entry: &Value) -> Option<&str> {
    if json::get_str(entry, &["type"]) != Some("content") {
        return None;
    }
    json::get_str(entry, &["content", "text"])
}

/// Bound every accumulated field of a `rawOutput` object, one level of nesting at a time.
///
/// **Returns the same `Rc` when nothing changed**: [`decide_tool_emission`] compares by reference, so a defensive copy would turn
/// every update into a change and defeat coalescing outright.
pub fn bound_raw_output(raw_output: &Rc<Value>) -> Rc<Value> {
    match raw_output.as_object().and_then(bound_raw_object) {
        Some(next) => Rc::new(Value::Object(next)),
        None => raw_output.clone(),
    }
}

/// Bound each text entry of a `content[]` array independently. Same identity rule as [`bound_raw_output`].
pub fn bound_tool_content(content: &Rc<Value>) -> Rc<Value> {
    let Some(entries) = content.as_array() else {
        return content.clone();
    };
    let mut changed = false;
    let next = entries
        .iter()
        .map(|entry| {
            let Some(bounded) = content_entry_text(entry).and_then(bound_tool_output_text) else {
                return entry.clone();
            };
            changed = true;
            let mut entry = entry.clone();
            entry["content"]["text"] = bounded.into();
            entry
        })
        .collect();
    if changed { Rc::new(Value::Array(next)) } else { content.clone() }
}

/// The joined, bounded text of a `content[]` array, or `None`.
pub fn tool_content_text(content: Option<&Value>) -> Option<String> {
    let entries = content?.as_array()?;
    let chunks: Vec<&str> = entries.iter().filter_map(content_entry_text).map(str16::trim).filter(|text| !text.is_empty()).collect();
    if chunks.is_empty() {
        return None;
    }
    let joined = chunks.join("\n");
    Some(bound_tool_output_text(&joined).unwrap_or(joined))
}

const TOOL_UPDATE_MIN_GROWTH_CHARS: i64 = 256;
const TOOL_UPDATE_COALESCE_LIMIT: i64 = 10;

/// A tool call as its last frame left it, as far as emission is concerned. Embedded in the adapter's own track of the call.
#[derive(Clone, Debug, Default)]
pub struct ToolCallSnapshot {
    pub title: Option<String>,
    pub status: Option<String>,
    pub detail: Option<String>,
    /// Compared by reference (`Rc::ptr_eq`), as is `raw_output`; a string, number, boolean or `null` by value.
    pub content: Option<Rc<Value>>,
    pub raw_output: Option<Rc<Value>>,
}

/// Whether to emit the update, and how many have been skipped since the last emission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoalesceDecision {
    pub emit: bool,
    pub skipped: i64,
}

/// JavaScript's `===`: an object or an array is only itself, anything else is compared by value.
fn same_value(previous: Option<&Rc<Value>>, next: Option<&Rc<Value>>) -> bool {
    match (previous, next) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b) || (!matches!(**a, Value::Object(_) | Value::Array(_)) && json::deep_equal(a, b)),
        _ => false,
    }
}

/// By reference, which works only because the bounding helpers preserve identity when nothing changed.
fn tool_output_unchanged(previous: &ToolCallSnapshot, next: &ToolCallSnapshot) -> bool {
    same_value(previous.content.as_ref(), next.content.as_ref()) && same_value(previous.raw_output.as_ref(), next.raw_output.as_ref())
}

/// How much has actually been produced, in UTF-16 units. Measuring only `detail` was T3's original bug: a command tool pins
/// `detail` to the command string, so live stdout growth would never be seen.
pub fn tool_progress_length(snapshot: &ToolCallSnapshot) -> i64 {
    let mut length = snapshot.detail.as_deref().map_or(0, str16::len);
    if let Some(entries) = snapshot.content.as_ref().and_then(|content| content.as_array()) {
        length = length.max(entries.iter().filter_map(|entry| json::get_str(entry, &["content", "text"])).map(str16::len).sum());
    }
    if let Some(raw) = snapshot.raw_output.as_ref().and_then(|raw| raw.as_object()) {
        length = length.max(RAW_OUTPUT_TEXT_FIELDS.iter().filter_map(|field| raw.get(*field)?.as_str()).map(str16::len).sum());
    }
    length as i64
}

/// What [`decide_tool_emission`] decides on.
#[derive(Clone, Copy, Debug)]
pub struct ToolEmissionInput<'a> {
    pub previous: Option<&'a ToolCallSnapshot>,
    pub next: &'a ToolCallSnapshot,
    pub last_emitted_progress_length: Option<i64>,
    pub skipped_since_emit: i64,
}

/// Always on completed/failed or a title/status change, otherwise only when progress moved ≥ 256 chars or 10 updates were skipped
/// (§4.5). A *shrinking* bounded tail window is also meaningful movement. An **unchanged** update does not count as a skip.
pub fn decide_tool_emission(input: ToolEmissionInput<'_>) -> CoalesceDecision {
    let ToolEmissionInput { previous, next, last_emitted_progress_length, skipped_since_emit } = input;
    const EMIT: CoalesceDecision = CoalesceDecision { emit: true, skipped: 0 };
    if matches!(next.status.as_deref(), Some("completed" | "failed")) {
        return EMIT;
    }
    let Some(previous) = previous.filter(|previous| previous.title == next.title && previous.status == next.status) else {
        return EMIT;
    };
    if previous.detail == next.detail && tool_output_unchanged(previous, next) {
        return CoalesceDecision { emit: false, skipped: skipped_since_emit };
    }
    let progress = tool_progress_length(next);
    let grew = last_emitted_progress_length.is_none_or(|last| (progress - last).abs() >= TOOL_UPDATE_MIN_GROWTH_CHARS);
    if grew || skipped_since_emit + 1 >= TOOL_UPDATE_COALESCE_LIMIT {
        return EMIT;
    }
    CoalesceDecision { emit: false, skipped: skipped_since_emit + 1 }
}

/// ACP `ToolKind` → the item type an activity row is classified under. Not interchangeable with [`request_type_from_tool_kind`]: the
/// two differ on `read` and on `search`/`fetch`.
pub fn item_type_from_tool_kind(kind: Option<&str>) -> ToolLifecycleItemType {
    match kind {
        Some("execute") => ToolLifecycleItemType::CommandExecution,
        Some("edit" | "delete" | "move") => ToolLifecycleItemType::FileChange,
        Some("search" | "fetch") => ToolLifecycleItemType::WebSearch,
        // `read` lands here deliberately: T3's item map has no `read` case, only its *permission* map does.
        _ => ToolLifecycleItemType::DynamicToolCall,
    }
}

/// ACP `ToolKind` → the canonical request type of an approval (§4.3).
pub fn request_type_from_tool_kind(kind: Option<&str>) -> CanonicalRequestType {
    match kind {
        Some("execute") => CanonicalRequestType::ExecCommandApproval,
        Some("read") => CanonicalRequestType::FileReadApproval,
        Some("edit" | "delete" | "move") => CanonicalRequestType::FileChangeApproval,
        _ => CanonicalRequestType::DynamicToolCall,
    }
}

/// `_meta["x.ai/tool"].kind` → the ACP `ToolKind` vocabulary the two maps above are written against.
///
/// Grok's own kinds are finer-grained, and the first `tool_call` frame of a call carries **no ACP `kind` at all**, only the vendor
/// block, so without this a file write arrives as `dynamic_tool_call` and renders as a generic tool row instead of a file change.
pub fn acp_kind_from_vendor_kind(kind: Option<&str>) -> Option<&'static str> {
    match kind? {
        "execute" => Some("execute"),
        "write" | "edit" => Some("edit"),
        "search" => Some("search"),
        "read" => Some("read"),
        // No ACP kind means a listing; `other` keeps it a dynamic tool row, which is what it is.
        "list" => Some("other"),
        _ => None,
    }
}

/// Trimmed, or `None` when blank. For a kind that is still JSON pass `.and_then(Value::as_str)`: any other type is no kind.
pub fn normalize_tool_kind(kind: Option<&str>) -> Option<&str> {
    json::non_empty(kind.map(str16::trim))
}

/// `value.join(" ")` of an array of strings, `None` for anything else.
fn joined_strings(value: Option<&Value>) -> Option<String> {
    Some(value?.as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?.join(" "))
}

/// The shell command a tool call is running, if it has one. Grok's `rawInput` is `{variant:"Bash", command, description,
/// is_background}`; other providers use `executable`/`args`, and the title may carry it in backticks.
pub fn extract_tool_command(raw_input: Option<&Value>, title: Option<&str>) -> Option<String> {
    let text = |value: Option<&Value>| json::non_empty(value.and_then(Value::as_str).map(str16::trim)).map(str::to_owned);
    if let Some(record) = json::record(raw_input) {
        let command = record.get("command");
        if let Some(command) = text(command) {
            return Some(command);
        }
        if let Some(joined) = joined_strings(command) {
            let joined = str16::trim(&joined);
            if !joined.is_empty() {
                return Some(joined.to_owned());
            }
        }
        if let Some(executable) = text(record.get("executable")) {
            return Some(match joined_strings(record.get("args")) {
                Some(args) => str16::trim(&format!("{executable} {args}")).to_owned(),
                None => executable,
            });
        }
    }
    let quoted = rt::re!(r"`([^`]+)`", "").exec(title?)?;
    json::non_empty(Some(str16::trim(quoted.str(1)))).map(str::to_owned)
}

#[cfg(test)]
#[path = "tool_output_test.rs"]
mod tool_output_test;
