//! Port of apps/daemon/src/agent-host/session-tools/endpoint.ts
//!
//! The loopback MCP endpoint Codex, Grok and OpenCode reach their `orquester` tools through (design §1.2): Streamable HTTP,
//! stateless, JSON responses, on `127.0.0.1:<ephemeral port>/mcp`, one listener per host process, started on the first
//! credential issued.
//!
//! Every request must carry a live credential (`Authorization: Bearer …`, `credentials.rs`), anything else is a 401, and the
//! thread a call acts as is the one that credential was issued for, never anything in the request.
//!
//! The list a request is served is its thread's CURRENT list (`list_for`, the manifest's names; unified MCP design 2026-10-15
//! §9.4). Stateless, so nothing is pushed: a changed list reaches a provider that re-lists on its own or through its session's
//! restart.
//!
//! `/mcp/denied` (no credential, nothing of any thread) is the inert server a denied MCP server name is shadowed with (Grok: an
//! ACP entry replaces the user's config entry of that name, §12.1): it lists no tools and refuses every call.
//!
//! Cancellation: a provider that cancels a call sends `notifications/cancelled` naming its JSON-RPC id, in a separate POST a
//! stateless server cannot tie to the first. So in-flight calls are filed by (grant, request id) and such a notification aborts
//! its own grant's call; a request whose connection closes before its answer aborts its calls too.
use super::credentials::{SessionToolCredentials, SessionToolGrantScope};
use super::mcp_server::{SessionToolInvocation, SessionToolsListSource};
use indexmap::IndexMap;
use mcp_sdk::types::CallToolResult;
use rt::abort::AbortController;
use rt::http::Server;
use rt::{LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// 16 MiB, as the daemon's own route.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

pub const SESSION_TOOLS_ENDPOINT_PATH: &str = "/mcp";

/// The inert server's path (a denied server name's shadow).
pub const SESSION_TOOLS_DENIED_PATH: &str = "/mcp/denied";

/// The running listener. Shared as `Rc<SessionToolsEndpoint>`.
pub struct SessionToolsEndpoint {
    /// `http://127.0.0.1:<port>/mcp`.
    pub url: String,
    /// `http://127.0.0.1:<port>/mcp/denied`.
    pub denied_url: String,
    server: Server,
    /// `<grantId>\0<type of the request id>:<request id>` → the call's abort; shared with the request handler.
    in_flight: Rc<RefCell<IndexMap<String, AbortController>>>,
}

impl SessionToolsEndpoint {
    /// Abort every call in flight, stop listening and cut the connections, all before this returns. The promise resolves once
    /// the listener is closed.
    pub fn close(&self) -> Promise<()> {
        todo!()
    }
}

/// `{ warn(message, detail?) }`: the host's logger, as the session tools use it.
pub trait SessionToolsLogger {
    fn warn(&self, message: &str, detail: Option<&Value>);
}

/// What the endpoint serves with.
#[derive(Clone)]
pub struct SessionToolsEndpointOptions {
    pub credentials: Rc<SessionToolCredentials>,
    /// The thread's current list, read per request.
    pub list_for: Rc<dyn Fn(&SessionToolGrantScope) -> Rc<dyn SessionToolsListSource>>,
    /// Run one call as the scope's thread.
    pub invoke: Rc<dyn Fn(SessionToolGrantScope, SessionToolInvocation) -> LocalBoxFuture<'static, Result<CallToolResult>>>,
    pub logger: Option<Rc<dyn SessionToolsLogger>>,
}

/// Start the listener on an ephemeral loopback port. Fails as `listen` does.
pub async fn start_session_tools_endpoint(options: SessionToolsEndpointOptions) -> Result<Rc<SessionToolsEndpoint>> {
    todo!()
}
