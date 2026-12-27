//! Port of apps/daemon/src/agent-host/adapters/claude/classify.ts
//!
//! Claude adapter: tool classification and one-line summaries (spec §4.2, §4.3).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` (`classifyToolItemType`, `isReadOnlyToolName`,
//! `classifyRequestType`, `summarizeToolRequest`, `titleForTool`), corrected against the real CLI (see the notes below).
//!
//! An `unknown` argument is an `Option<&Value>`: `None` is JS `undefined`, so `record.get("key")` passes as it is.
use orq_api_agent_chat_13::api_pkg::agent_chat::{CanonicalItemType, CanonicalRequestType, RuntimeContentStreamKind};
use rt::json::{self, Map, Value};
use rt::{Regex, str16};
use serde::Serialize;

/// Extensions the image viewer can render, so a `Read` of one is `image_view`.
const IMAGE_PREVIEW_EXTENSIONS: [&str; 7] = [".gif", ".jpeg", ".jpg", ".png", ".webp", ".bmp", ".svg"];

/// The step-list tools of CLI 2.1.210. They are **not** `TodoWrite` (fixtures/claude README observation 3) and they are not file
/// changes either: T3's substring ladder lands `TaskCreate` on `file_change` because the name contains "create", which would badge a
/// to-do row as an edit.
const CLAUDE_STEP_LIST_TOOLS: [&str; 3] = ["TaskCreate", "TaskUpdate", "TaskList"];

/// Whether `tool_name` is one of the step-list tools (`TaskCreate`, `TaskUpdate`, `TaskList`).
pub fn is_step_list_tool(tool_name: &str) -> bool {
    CLAUDE_STEP_LIST_TOOLS.contains(&str16::trim(tool_name))
}

/// The legacy to-do tool. Kept so a fixture or an older CLI that still emits `TodoWrite {todos:[…]}` keeps producing
/// `turn.plan.updated`.
pub fn is_todo_tool(tool_name: &str) -> bool {
    tool_name.to_lowercase().contains("todowrite")
}

/// `a ?? b`.
fn coalesce<'v>(a: Option<&'v Value>, b: Option<&'v Value>) -> Option<&'v Value> {
    a.filter(|value| !value.is_null()).or(b)
}

fn read_tool_image_path<'v>(tool_name: &str, input: &'v Map<String, Value>) -> Option<&'v str> {
    let normalized = str16::trim(tool_name).to_lowercase();
    if normalized != "read" && normalized != "read file" {
        return None;
    }
    let value = str16::trim(coalesce(input.get("file_path"), input.get("path"))?.as_str()?);
    let dot = value.rfind('.')?;
    IMAGE_PREVIEW_EXTENSIONS.contains(&value[dot..].to_lowercase().as_str()).then_some(value)
}

/// Tool name (plus its input, where the input decides; `None` is `{}`) → the closed `CanonicalItemType` of §4.2.
///
/// *differs from T3:* the step-list tools, `ToolSearch` and an MCP tool's `mcp__` prefix get explicit arms ahead of the substring
/// ladder. T3's ladder classifies `TaskCreate` as `file_change` (it contains "create") and `ToolSearch` as a plain dynamic call by
/// accident rather than by decision; both are live tools on CLI 2.1.210. It read `mcp__github__create_issue` as a file change too, so a
/// running MCP call's row said "File change".
pub fn classify_tool_item_type(tool_name: &str, input: Option<&Map<String, Value>>) -> CanonicalItemType {
    if input.and_then(|input| read_tool_image_path(tool_name, input)).is_some() {
        return CanonicalItemType::ImageView;
    }
    // `TodoWrite` too: the substring ladder reads "write" and badged a to-do row as an edit.
    if is_step_list_tool(tool_name) || ["TodoWrite", "ToolSearch"].contains(&str16::trim(tool_name)) {
        return CanonicalItemType::DynamicToolCall;
    }
    let normalized = tool_name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| normalized.contains(word));
    // An MCP tool is named `mcp__<server>__<tool>`, and its words are the server's: `mcp__github__create_issue` is no file change,
    // whatever the ladder below would read into "create".
    if normalized.starts_with("mcp__") {
        return CanonicalItemType::McpToolCall;
    }
    // `Workflow` launches a fleet of agents: its run is the roster's workflow group.
    if has(&["agent", "subagent", "sub-agent"]) || normalized == "task" || normalized == "workflow" {
        return CanonicalItemType::CollabAgentToolCall;
    }
    if has(&["bash", "command", "shell", "terminal"]) {
        return CanonicalItemType::CommandExecution;
    }
    if has(&["edit", "write", "file", "patch", "replace", "create", "delete"]) {
        return CanonicalItemType::FileChange;
    }
    if has(&["mcp"]) {
        return CanonicalItemType::McpToolCall;
    }
    if has(&["websearch", "web search"]) {
        return CanonicalItemType::WebSearch;
    }
    if has(&["image"]) {
        return CanonicalItemType::ImageView;
    }
    CanonicalItemType::DynamicToolCall
}

fn is_read_only_tool_name(tool_name: &str) -> bool {
    let normalized = tool_name.to_lowercase();
    normalized == "read" || ["read file", "view", "grep", "glob", "search"].iter().any(|word| normalized.contains(word))
}

/// The canonical request type an approval card is filed under (§4.3). There is no plan-exit kind: `ExitPlanMode` never reaches here
/// because it is answered before any approval logic, and an MCP tool lands on `permission_approval`.
pub fn classify_request_type(tool_name: &str) -> CanonicalRequestType {
    if is_read_only_tool_name(tool_name) {
        return CanonicalRequestType::FileReadApproval;
    }
    match classify_tool_item_type(tool_name, None) {
        CanonicalItemType::CommandExecution => CanonicalRequestType::CommandExecutionApproval,
        CanonicalItemType::FileChange => CanonicalRequestType::FileChangeApproval,
        CanonicalItemType::McpToolCall => CanonicalRequestType::PermissionApproval,
        _ => CanonicalRequestType::DynamicToolCall,
    }
}

/// The row title of an item type.
pub fn title_for_tool(item_type: CanonicalItemType) -> &'static str {
    match item_type {
        CanonicalItemType::CommandExecution => "Command run",
        CanonicalItemType::FileChange => "File change",
        CanonicalItemType::McpToolCall => "MCP tool call",
        CanonicalItemType::CollabAgentToolCall => "Subagent task",
        CanonicalItemType::WebSearch => "Web search",
        CanonicalItemType::ImageView => "Image view",
        CanonicalItemType::DynamicToolCall => "Tool call",
        _ => "Item",
    }
}

/// The streamed-output kind a tool result's text belongs to, if any: `CommandOutput` or `FileChangeOutput`.
pub fn tool_result_stream_kind(item_type: CanonicalItemType) -> Option<RuntimeContentStreamKind> {
    match item_type {
        CanonicalItemType::CommandExecution => Some(RuntimeContentStreamKind::CommandOutput),
        CanonicalItemType::FileChange => Some(RuntimeContentStreamKind::FileChangeOutput),
        _ => None,
    }
}

pub const SUMMARY_MAX_CHARS: i64 = 400;

/// `JSON.stringify(value)`, or `None` where it throws. Takes a `Value`, a `Map` or any serialisable type.
pub fn safe_json<T: Serialize + ?Sized>(value: &T) -> Option<String> {
    json::try_stringify(value, "").ok()
}

/// The one-line detail an activity row and an approval card show. The provider's own `description` beats anything reconstructed
/// here, so the caller prefers `canUseTool`'s `description` when it has one (fixtures README observation 11).
pub fn summarize_tool_request(tool_name: &str, input: &Map<String, Value>) -> String {
    if let Some(image_path) = read_tool_image_path(tool_name, input) {
        return image_path.to_owned();
    }

    if let Some(command) = trimmed_string(coalesce(input.get("command"), input.get("cmd"))) {
        return format!("{tool_name}: {}", str16::slice(&command, 0, SUMMARY_MAX_CHARS));
    }

    if tool_name == "Workflow"
        && let Some(label) = workflow_call_label(input)
    {
        return label;
    }

    if classify_tool_item_type(tool_name, None) == CanonicalItemType::CollabAgentToolCall {
        let prompt = || trimmed_string(input.get("prompt")).map(|prompt| str16::slice(&prompt, 0, 200).into_owned());
        if let Some(label) = trimmed_string(input.get("description")).or_else(prompt) {
            return label;
        }
    }

    let serialized = safe_json(input).unwrap_or_else(|| "[unserializable input]".to_owned());
    if str16::len(&serialized) as i64 <= SUMMARY_MAX_CHARS {
        return format!("{tool_name}: {serialized}");
    }
    format!("{tool_name}: {}...", str16::slice(&serialized, 0, SUMMARY_MAX_CHARS - 3))
}

/// A `Workflow` call in one line: `meta.name: meta.description` out of an inline script, else the saved workflow's name or the script
/// file it runs. `meta` must be a pure literal (the tool rejects anything else), so a string-literal match reads it without evaluating
/// the script.
fn workflow_call_label(input: &Map<String, Value>) -> Option<String> {
    let script = input.get("script").and_then(Value::as_str).unwrap_or("");
    let meta_field = |pattern: &Regex| -> Option<String> {
        // TS has no `u` flag: with it an escaped emoji stays whole here, as its two halves do there.
        let unescaped = rt::re!(r"\\(.)", "gu").replace(&pattern.exec(script)?.whole(2)?, "$1");
        let value = str16::trim(&unescaped);
        (!value.is_empty()).then(|| value.to_owned())
    };
    let name = meta_field(rt::re!(r#"\bname\s*:\s*(['"`])((?:\\.|(?!\1)[^\\])*)\1"#)).or_else(|| trimmed_string(input.get("name")));
    let description = meta_field(rt::re!(r#"\bdescription\s*:\s*(['"`])((?:\\.|(?!\1)[^\\])*)\1"#));
    let label = match (name, description) {
        (Some(name), Some(description)) => Some(format!("{name}: {description}")),
        (name, description) => name.or(description).or_else(|| trimmed_string(input.get("scriptPath"))),
    };
    label.map(|label| str16::slice(&label, 0, SUMMARY_MAX_CHARS).into_owned())
}

const TOOL_USE_ERROR_PREFIX: &str = "<tool_use_error>";

/// A `tool_result` the CLI itself refused, with no approval behind it. The CLI gates first and silently (fixtures README observation
/// 1): the only marker is an error result whose text opens with `<tool_use_error>`, so the timeline would otherwise render a policy
/// denial as an ordinary tool failure.
pub fn is_cli_denial_result(is_error: bool, text: &str) -> bool {
    is_error && str16::trim_start(text).starts_with(TOOL_USE_ERROR_PREFIX)
}

/// The denial sentence without the `<tool_use_error>` wrapper.
pub fn cli_denial_reason(text: &str) -> String {
    let trimmed = str16::trim(text);
    let without_open = trimmed.strip_prefix(TOOL_USE_ERROR_PREFIX).unwrap_or(trimmed);
    let reason = without_open.rsplit_once("</tool_use_error>").map_or(without_open, |(before, _)| before);
    str16::trim(reason).to_owned()
}

/// `value` parsed, when it is a JSON object.
pub fn try_parse_json_record(value: &str) -> Option<Map<String, Value>> {
    if str16::trim(value).is_empty() {
        return None;
    }
    match json::parse(value).ok()? {
        Value::Object(record) => Some(record),
        _ => None,
    }
}

/// A string's trimmed text; `None` for anything else and for a blank one.
pub fn trimmed_string(value: Option<&Value>) -> Option<String> {
    let trimmed = str16::trim(value?.as_str()?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// A finite number of 0 or more, floored; `None` for anything else.
pub fn non_negative_int(value: Option<&Value>) -> Option<i64> {
    json::num(value?).filter(|value| value.is_finite() && *value >= 0.0).map(|value| value.floor() as i64)
}

/// Text out of a `tool_result` block's `content`, which is either a string or an array of content blocks.
pub fn extract_text_content(value: Option<&Value>) -> String {
    let part = |entry: &Value| match entry {
        Value::String(text) => Some(text.clone()),
        Value::Object(block) if block.get("type").and_then(Value::as_str) == Some("text") => {
            block.get("text").and_then(Value::as_str).map(str::to_owned)
        }
        _ => None,
    };
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(entries)) => entries.iter().filter_map(part).collect(),
        _ => String::new(),
    }
}

#[cfg(test)]
#[path = "classify_test.rs"]
mod classify_test;
