//! Port of apps/daemon/src/agent-host/adapters/claude/classify.ts
//!
//! Claude adapter: tool classification and one-line summaries (spec §4.2, §4.3).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` (`classifyToolItemType`, `isReadOnlyToolName`,
//! `classifyRequestType`, `summarizeToolRequest`, `titleForTool`), corrected against the real CLI (see the notes below).
//!
//! An `unknown` argument is an `Option<&Value>`: `None` is JS `undefined`, so `record.get("key")` passes as it is.
use orq_api_agent_chat_13::api_pkg::agent_chat::{CanonicalItemType, CanonicalRequestType, RuntimeContentStreamKind};
use rt::json::{Map, Value};
use rt::str16;
use serde::Serialize;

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

/// Tool name (plus its input, where the input decides; `None` is `{}`) → the closed `CanonicalItemType` of §4.2.
///
/// *differs from T3:* the step-list tools, `ToolSearch` and an MCP tool's `mcp__` prefix get explicit arms ahead of the substring
/// ladder. T3's ladder classifies `TaskCreate` as `file_change` (it contains "create") and `ToolSearch` as a plain dynamic call by
/// accident rather than by decision; both are live tools on CLI 2.1.210. It read `mcp__github__create_issue` as a file change too, so a
/// running MCP call's row said "File change".
pub fn classify_tool_item_type(tool_name: &str, input: Option<&Map<String, Value>>) -> CanonicalItemType {
    todo!()
}

/// The canonical request type an approval card is filed under (§4.3). There is no plan-exit kind: `ExitPlanMode` never reaches here
/// because it is answered before any approval logic, and an MCP tool lands on `permission_approval`.
pub fn classify_request_type(tool_name: &str) -> CanonicalRequestType {
    todo!()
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

/// `JSON.stringify(value)`, or `None` where it throws. Takes a `Value`, a `Map` or any serialisable type.
pub fn safe_json<T: Serialize + ?Sized>(value: &T) -> Option<String> {
    todo!()
}

/// The one-line detail an activity row and an approval card show. The provider's own `description` beats anything reconstructed
/// here, so the caller prefers `canUseTool`'s `description` when it has one (fixtures README observation 11).
pub fn summarize_tool_request(tool_name: &str, input: &Map<String, Value>) -> String {
    todo!()
}

/// A `tool_result` the CLI itself refused, with no approval behind it. The CLI gates first and silently (fixtures README observation
/// 1): the only marker is an error result whose text opens with `<tool_use_error>`, so the timeline would otherwise render a policy
/// denial as an ordinary tool failure.
pub fn is_cli_denial_result(is_error: bool, text: &str) -> bool {
    todo!()
}

/// The denial sentence without the `<tool_use_error>` wrapper.
pub fn cli_denial_reason(text: &str) -> String {
    todo!()
}

/// `value` parsed, when it is a JSON object.
pub fn try_parse_json_record(value: &str) -> Option<Map<String, Value>> {
    todo!()
}

/// A string's trimmed text; `None` for anything else and for a blank one.
pub fn trimmed_string(value: Option<&Value>) -> Option<String> {
    todo!()
}

/// A finite number of 0 or more, floored; `None` for anything else.
pub fn non_negative_int(value: Option<&Value>) -> Option<i64> {
    todo!()
}

/// Text out of a `tool_result` block's `content`, which is either a string or an array of content blocks.
pub fn extract_text_content(value: Option<&Value>) -> String {
    todo!()
}
