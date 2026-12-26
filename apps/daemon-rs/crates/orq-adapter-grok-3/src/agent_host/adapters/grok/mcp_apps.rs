//! Port of apps/daemon/src/agent-host/adapters/grok/mcp-apps.ts
//!
//! Grok adapter: MCP Apps (spec 2026-10-14 §3): what the CLI says about a UI resource, and the client→agent extension requests that reach the
//! thread's MCP servers through the CLI's own MCP client. Pure; `session.rs` drives it.
//!
//! Evidence (Grok CLI 1.0.46, probed 2026-10-14 against a stub MCP Apps server; xAI publishes no schema):
//!
//! - The CLI's MCP client always declares `extensions: {"io.modelcontextprotocol/ui": {mimeTypes: ["text/html;profile=mcp-app"]}}` to the
//!   user's servers (client name `grok-shell-apps`), whatever the ACP client declares.
//! - A completed `use_tool` call of an MCP tool ends with a `tool_call_update` whose `_meta` IS the tool definition's `_meta`
//!   (`ui.resourceUri`, `ui.visibility`) and whose `rawOutput` is `{type: "MCP", server_name, tool_name, output: {OkayOutput: text}}`:
//!   `structuredContent` folded into that text, the result's own `_meta` dropped.
//! - `_x.ai/mcp/read_resource {sessionId, server, uri}` answers `{result: {contents}}`, each content's `_meta` intact.
//! - `_x.ai/mcp/call {sessionId, server, tool, arguments}` answers `{result: {content}}` (no `structuredContent`, no `_meta`).
//! - `_x.ai/mcp/list {sessionId}` answers `{result: {servers: [{name, session: {status, tools: [{name, description, _meta, enabled}]}}]}}`: no
//!   annotations, so no tool reads as read-only here and every app call asks.
//! - Only the underscore spelling exists for these three (the bare `x.ai/…` answers -32601).
//! - `_x.ai/mcp/tools_changed {sessionId, serverName, tools}` reports a server's catalog (with each tool's `_meta`) when it connects or
//!   changes.
use orq_agent_host_boxes_1::agent_host::adapter::AdapterMcpTool;
use orq_api_agent_chat_13::api_pkg::agent_chat::{McpAppCallToolResult, McpAppReference, RuntimeEvent};
use serde_json::Value;
use std::rc::Rc;

pub const GROK_MCP_LIST_METHOD: &str = "_x.ai/mcp/list";
pub const GROK_MCP_CALL_METHOD: &str = "_x.ai/mcp/call";
pub const GROK_MCP_READ_RESOURCE_METHOD: &str = "_x.ai/mcp/read_resource";
/// Agent → client: one server's tool catalog changed (`{sessionId, serverName, tools}`, seen in the 1.0.46 probe). Bare spelling: the peer
/// registers both.
pub const GROK_MCP_TOOLS_CHANGED_METHOD: &str = "x.ai/mcp/tools_changed";

/// The completed MCP call a `session/update` reports whose tool names a `ui://` resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrokMcpAppCall {
    pub tool_call_id: String,
    pub server: String,
    pub tool: String,
    pub resource_uri: String,
}

/// The app a `session/update` frame (its params, as they came) names, when it is one to capture: a completed `tool_call_update` of an MCP
/// tool (`rawOutput.type === "MCP"`) whose `_meta` names a `ui://` resource. The caller checks the session is the parent's: a subagent's call
/// is a row of the subagent's.
///
/// Every MCP call reaches Grok's model through `use_tool` (fixture 32): the first frames are titled `use_tool` with `rawInput.tool_name`
/// qualified as `<server>__<tool>`, and only this completed frame, whose `_meta` is the tool definition's, names the server and the tool
/// apart, in `rawOutput`. Those two fields are the call's identity here and on the row (`mcp_call_of_activity_payload`); the qualified name
/// is never split, as a server name may itself hold `__`. A session-tools server's call (Orquester's own `orquester`, design 2026-10-14 §1)
/// is never an app: its pages are `visual` rows.
pub fn grok_mcp_app_call_of(notification: &Value) -> Option<GrokMcpAppCall> {
    todo!()
}

/// The completion of call `tool_call_id` with its app (`data.mcpApp`); any other event passes through.
pub fn with_grok_mcp_app(tool_call_id: &str, mcp_app: McpAppReference) -> Rc<dyn Fn(RuntimeEvent) -> RuntimeEvent> {
    todo!()
}

/// `_x.ai/mcp/read_resource`'s contents.
pub fn grok_resource_contents(response: &Value) -> Vec<Value> {
    todo!()
}

/// `_x.ai/mcp/call`'s answer as a `CallToolResult`.
pub fn grok_call_tool_result(response: &Value) -> McpAppCallToolResult {
    todo!()
}

/// One server's tools in `_x.ai/mcp/list`'s answer; an unknown server has none.
pub fn grok_mcp_tools(response: &Value, server: &str) -> Vec<AdapterMcpTool> {
    todo!()
}
