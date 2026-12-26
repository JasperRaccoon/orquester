//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 3262-3337, 3661-3664, 3681-3695): MCP Apps (spec 2026-10-14 §3). An app's
//! requests, through Codex's own MCP client: any server the user configured works without Orquester connecting to it, under the thread's own
//! credentials.
use super::CodexSession;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterMcpTool, McpAppCallToolInput, McpAppReadResourceInput, McpAppResourceContents};
use orq_api_agent_chat_13::api_pkg::agent_chat::McpAppCallToolResult;
use rt::{Promise, Result};
use std::rc::Rc;

/// Pages of `mcpServerStatus/list` read looking for one server.
const MCP_STATUS_MAX_PAGES: usize = 10;
/// An app's tool call or resource read: as long as a tool may take, never unbounded.
const MCP_APP_REQUEST_MS: i64 = 120_000;

impl CodexSession {
    /// The server's tools as this session's MCP client lists them, reused for a while.
    pub fn mcp_list_tools(self: &Rc<Self>, server: &str) -> Promise<Result<Vec<AdapterMcpTool>>> {
        todo!()
    }

    /// An app's tool call.
    pub fn mcp_call_tool(self: &Rc<Self>, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        todo!()
    }

    /// An app's resource read.
    pub fn mcp_read_resource(self: &Rc<Self>, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        todo!()
    }
}
