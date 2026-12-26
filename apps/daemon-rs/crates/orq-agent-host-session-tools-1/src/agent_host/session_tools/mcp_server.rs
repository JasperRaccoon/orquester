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
use mcp_sdk::server::mcp::McpServer;
use mcp_sdk::types::{CallToolResult, RequestId, Tool};
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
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
pub fn call_id_from_meta(meta: Option<&Value>) -> Option<String> {
    todo!()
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
        todo!()
    }
}

/// The server of one thread: `source`'s list, every accepted call through `invoke`.
pub fn build_session_tools_mcp_server(source: Rc<dyn SessionToolsListSource>, invoke: InvokeSessionTool) -> SessionToolsMcpServer {
    todo!()
}

/// The inert server a denied MCP server name is shadowed with (Grok: an ACP `mcpServers` entry of the same name replaces the
/// user's config entry; probed on 1.0.46): it lists no tools and refuses every call. Holds nothing and acts as no thread.
pub fn build_denied_mcp_server() -> Rc<McpServer> {
    todo!()
}
