//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 3262-3337, 3661-3664, 3681-3695): MCP Apps. An app's
//! requests, through Codex's own MCP client: any server the user configured works without Orquester connecting to it, under the thread's own
//! credentials.
use super::CodexSession;
use super::state::object;
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::CodexPeer;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterMcpTool, McpAppCallToolInput, McpAppReadResourceInput, McpAppResourceContents};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{McpAppCallToolResult, normalize_mcp_app_tool_result};
use rt::{Promise, Result, json};
use serde_json::{Value, json};
use std::rc::Rc;

/// Pages of `mcpServerStatus/list` read looking for one server.
const MCP_STATUS_MAX_PAGES: usize = 10;
/// An app's tool call or resource read: as long as a tool may take, never unbounded.
const MCP_APP_REQUEST_MS: i64 = 120_000;

impl CodexSession {
    /// The server's tools as this session's MCP client lists them, reused for a while.
    pub fn mcp_list_tools(self: &Rc<Self>, server: &str) -> Promise<Result<Vec<AdapterMcpTool>>> {
        let (session, server) = (self.clone(), server.to_owned());
        rt::spawn(async move {
            // `tool-info` then `call-tool` list the same server back to back.
            if let Some(cached) = session.app_tools.get(&server) {
                return Ok(cached);
            }
            let tools = session.list_server_tools(&server).await?;
            session.app_tools.set(server, tools.clone());
            Ok(tools)
        })
    }

    /// An app's tool call.
    pub fn mcp_call_tool(self: &Rc<Self>, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        let session = self.clone();
        rt::spawn(async move {
            let peer = session.require_peer()?;
            let thread_id = session.require_provider_thread_id()?;
            let params = json!({ "threadId": thread_id, "server": input.server, "tool": input.tool, "arguments": input.arguments });
            Ok(normalize_mcp_app_tool_result(&session.app_request(&peer, "mcpServer/tool/call", params, MCP_APP_REQUEST_MS).await?))
        })
    }

    /// An app's resource read.
    pub fn mcp_read_resource(self: &Rc<Self>, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        let session = self.clone();
        rt::spawn(async move {
            let peer = session.require_peer()?;
            let thread_id = session.require_provider_thread_id()?;
            let params = json!({ "threadId": thread_id, "server": input.server, "uri": input.uri });
            let response = session.app_request(&peer, "mcpServer/resource/read", params, MCP_APP_REQUEST_MS).await?;
            Ok(McpAppResourceContents { contents: json::get_array(&response, &["contents"]).cloned().unwrap_or_default() })
        })
    }

    async fn list_server_tools(&self, server: &str) -> Result<Vec<AdapterMcpTool>> {
        let peer = self.require_peer()?;
        let thread_id = self.require_provider_thread_id()?;
        let mut cursor: Option<String> = None;
        // Paged: a host with many servers answers in pages; bounded all the same.
        for _ in 0..MCP_STATUS_MAX_PAGES {
            let params = object([
                ("threadId", Some(thread_id.clone().into())),
                ("detail", Some("toolsAndAuthOnly".into())),
                ("cursor", cursor.map(Value::from)),
            ]);
            let response = self.app_request(&peer, "mcpServerStatus/list", params, AGENT_HOST_DEADLINES.probe_ms).await?;
            let mut entries = json::get_array(&response, &["data"]).into_iter().flatten();
            if let Some(entry) = entries.find(|entry| json::get_str(entry, &["name"]) == Some(server)) {
                let tools = json::get_object(entry, &["tools"]).into_iter().flat_map(|tools| tools.values());
                return Ok(tools.map(adapter_mcp_tool).collect());
            }
            cursor = json::get_str(&response, &["nextCursor"]).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(Vec::new())
    }

    /// One request of an app under a deadline of its own. An expiry fails the request WITHOUT killing the child: a slow MCP server is not a wedged
    /// turn, and killing the child would end the turn it is running.
    fn app_request(&self, peer: &CodexPeer, method: &str, params: Value, timeout_ms: i64) -> Promise<Result<Value>> {
        let options = DeadlineOptions::new(format!("codex {method}"), timeout_ms).signal(self.options.context.signal.clone());
        with_deadline(peer.request_raw(method, Some(params)), options)
    }
}

/// A Codex `Tool` as the host's MCP Apps checks read it.
fn adapter_mcp_tool(tool: &Value) -> AdapterMcpTool {
    let title = json::get_str(tool, &["title"]).or_else(|| json::get_str(tool, &["annotations", "title"]));
    AdapterMcpTool {
        name: json::get_str(tool, &["name"]).unwrap_or_default().to_owned(),
        title: title.map(str::to_owned),
        read_only: json::get_bool(tool, &["annotations", "readOnlyHint"]) == Some(true),
        meta: tool.get("_meta").cloned(),
        definition: tool.clone(),
    }
}
