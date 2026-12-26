//! Port of apps/daemon/src/agent-host/session-tools/mcp-server.ts
//!
//! The `orquester` MCP server a thread's provider talks to (design 2026-10-14 §1.1; unified MCP design 2026-10-15 §9.4). Its
//! `tools/list` is the THREAD's current list (the manifest's names over the static catalog, `definitions.rs`), read on every
//! request, so a list that changes reaches the provider as soon as it re-lists: [`SessionToolsMcpServer::tools_changed`] sends
//! `notifications/tools/list_changed` (Claude's in-process server; the loopback endpoint builds one server per request and
//! pushes nothing).
//!
//! The host advertises and forwards; it never runs a handler. Arguments are forwarded RAW and validated by the daemon,
//! strictly, so every provider meets the same refusal text.
use mcp_sdk::server::ServerOptions;
use mcp_sdk::server::mcp::McpServer;
use mcp_sdk::types::{
    CallToolRequestSchema, CallToolResult, ErrorCode, Implementation, ListToolsRequestSchema, ListToolsResult, McpError, Meta, RequestId, Tool,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::SESSION_TOOLS_SERVER_NAME;
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Result, str16};
use serde_json::{Value, json};
use std::ops::Deref;
use std::rc::Rc;

pub const SESSION_TOOLS_SERVER_VERSION: &str = "2.0.0";

/// One call as the server hands it to the host.
#[derive(Clone)]
pub struct SessionToolInvocation {
    pub name: String,
    /// As the provider sent them; `{}` when it sent none.
    pub arguments: Value,
    /// The provider's tool-call id, when its request names one.
    pub call_id: Option<String>,
    /// The JSON-RPC id of the `tools/call`, which a `notifications/cancelled` names.
    pub request_id: Option<RequestId>,
    pub signal: AbortSignal,
}

/// Runs one call: the `invoke` a server is built with.
pub type InvokeSessionTool = Rc<dyn Fn(SessionToolInvocation) -> LocalBoxFuture<'static, Result<CallToolResult>>>;

/// The provider's own tool-call id from a request's `_meta`, where it sends one. Claude Code 2.1.x sends
/// `claudecode/toolUseId` (found in the CLI's strings); nothing else is relied on.
pub fn call_id_from_meta(meta: Option<&Meta>) -> Option<String> {
    let value = meta?.get("claudecode/toolUseId")?.as_str()?;
    (!value.is_empty() && str16::len(value) <= 256).then(|| value.to_owned())
}

/// What a server lists and accepts, read per request.
pub trait SessionToolsListSource {
    /// The tools to list now.
    fn list(&self) -> Rc<[Tool]>;
    /// Whether a call by `name` is forwarded: every name the host knows (the daemon refuses one it does not serve to the
    /// chat, in its own words), not only the listed ones.
    fn accepts(&self, name: &str) -> bool;
}

/// The SDK's [`McpServer`] with the list wired to a source. Derefs to the `Rc<McpServer>`, which Claude's SDK config takes as
/// its `instance` ([`Self::instance`]). A clone is the same server.
#[derive(Clone)]
pub struct SessionToolsMcpServer {
    server: Rc<McpServer>,
}

impl Deref for SessionToolsMcpServer {
    type Target = Rc<McpServer>;
    fn deref(&self) -> &Rc<McpServer> {
        &self.server
    }
}

impl SessionToolsMcpServer {
    /// The SDK server itself.
    pub fn instance(&self) -> Rc<McpServer> {
        self.server.clone()
    }

    /// Tell a connected client the list changed (`notifications/tools/list_changed`); a no-op unconnected.
    pub async fn tools_changed(&self) {
        if !self.server.is_connected() {
            return;
        }
        let _ = self.server.server.send_tool_list_changed().await;
    }
}

/// The server of one thread: `source`'s list, every accepted call through `invoke`.
pub fn build_session_tools_mcp_server(source: Rc<dyn SessionToolsListSource>, invoke: InvokeSessionTool) -> SessionToolsMcpServer {
    let server = McpServer::new(Implementation::new(SESSION_TOOLS_SERVER_NAME, SESSION_TOOLS_SERVER_VERSION), ServerOptions::default());
    // Fails only on a connected server, or without the capability it registers first.
    wire(&server, source, invoke).expect("a fresh server takes its handlers");
    SessionToolsMcpServer { server }
}

/// The low-level handlers, not `register_tool`: the list is the thread's, read per request, as the static catalog serialised it
/// (`definitions.rs`).
fn wire(server: &McpServer, source: Rc<dyn SessionToolsListSource>, invoke: InvokeSessionTool) -> Result<()> {
    server.server.register_capabilities(json!({ "tools": { "listChanged": true } }))?;
    let listed = source.clone();
    server.server.set_request_handler(ListToolsRequestSchema, move |_, _| {
        let listed = listed.clone();
        async move { Ok(ListToolsResult { tools: listed.list().to_vec(), ..ListToolsResult::default() }) }
    })?;
    // Our own tools/call: forward the RAW arguments, so the daemon's strict parse is the one validator for every provider (the
    // SDK's would strip unknown keys and answer a refusal in its own words).
    server.server.set_request_handler(CallToolRequestSchema, move |request, extra| {
        let (source, invoke) = (source.clone(), invoke.clone());
        async move {
            let params = request.params;
            if !source.accepts(&params.name) {
                return Err(McpError::new(ErrorCode::InvalidParams, format!("Tool {} not found", str16::slice(&params.name, 0, 100))).into());
            }
            let call_id = call_id_from_meta(params._meta.as_ref());
            invoke(SessionToolInvocation {
                name: params.name,
                arguments: Value::Object(params.arguments.unwrap_or_default()),
                call_id,
                request_id: Some(extra.request_id),
                signal: extra.signal,
            })
            .await
        }
    })
}

/// Lists nothing and accepts nothing.
struct NoTools;
impl SessionToolsListSource for NoTools {
    fn list(&self) -> Rc<[Tool]> {
        Rc::new([])
    }
    fn accepts(&self, _name: &str) -> bool {
        false
    }
}

/// The inert server a denied MCP server name is shadowed with (Grok: an ACP `mcpServers` entry of the same name replaces the
/// user's config entry; probed on 1.0.46): it lists no tools and refuses every call. Holds nothing and acts as no thread.
pub fn build_denied_mcp_server() -> Rc<McpServer> {
    let refuse: InvokeSessionTool = Rc::new(|_| Box::pin(async { Ok(CallToolResult { is_error: Some(true), ..CallToolResult::default() }) }));
    build_session_tools_mcp_server(Rc::new(NoTools), refuse).instance()
}
