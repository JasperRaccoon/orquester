//! Port of apps/daemon/src/agent-host/mcp-apps.ts
//!
//! Agent host: the requests an MCP App makes of its own MCP server (spec 2026-10-14 §3), `POST /threads/:id/mcp-apps/:operation`.
//!
//! The app is resolved from the tool call that produced it (the stored, unslimmed row the client names by its activity id), so it reaches
//! only that call's server, and only once the row's reference names that very server and tool
//! (`mcp_app_reference_of_activity_payload`). Each request runs through the thread's LIVE provider session
//! ([`AdapterMcpApps`](orq_agent_host_boxes_1::agent_host::adapter::AdapterMcpApps)), whose MCP client owns the connection and its
//! credentials: a stopped session is reported, never started, because an app view must not start a provider.
//!
//! What stays the client's: the consent asked before a non-read-only tool call or a chat message (UI behaviour, as an approval card is).
//! What is enforced here regardless of the client: the app's own server, its existence, a tool's `_meta.ui.visibility` (a tool hidden from
//! apps is refused), the body bounds.
//!
//! Ported in spirit from T3 Code (MIT): `apps/server/src/mcpApps/McpAppRequests.ts`.
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use orq_api_agent_chat_13::api_pkg::agent_chat::{McpAppOperation, ThreadItem};
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
use std::rc::Rc;

/// `item_id` → the stored row, unslimmed (`GET …/items/:itemId`'s read).
pub type ReadItem = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<ThreadItem>>>>;

/// What [`run_mcp_app_request`] runs on.
#[derive(Clone)]
pub struct McpAppRequestDeps {
    pub thread_id: String,
    /// The thread's adapter, or `None` when none is registered for it.
    pub adapter: Option<Rc<dyn AgentAdapter>>,
    pub read_item: ReadItem,
}

/// Whether `value` spells an [`McpAppOperation`]; [`McpAppOperation::from_name`] reads it.
pub fn is_mcp_app_operation(value: &str) -> bool {
    McpAppOperation::from_name(value).is_some()
}

/// Run one request. `body` is the JSON the daemon forwarded: `itemId` plus the operation's own fields (`McpApp…Request`). Fails with an
/// [`AgentChatCommandError`](orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError), which the server
/// maps to the §6.2 envelope, or with what `read_item` failed with.
pub async fn run_mcp_app_request(deps: &McpAppRequestDeps, operation: McpAppOperation, body: &Value) -> Result<Value> {
    let _ = (deps, operation, body);
    todo!()
}
