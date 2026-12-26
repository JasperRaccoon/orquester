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
use super::credentials::{SessionToolCredentials, SessionToolGrantScope, bearer_token};
use super::mcp_server::{InvokeSessionTool, SessionToolInvocation, SessionToolsListSource, build_denied_mcp_server, build_session_tools_mcp_server};
use indexmap::IndexMap;
use mcp_sdk::server::mcp::McpServer;
use mcp_sdk::server::streamable_http::StreamableHTTPServerTransport;
use mcp_sdk::server::web_standard_streamable_http::StreamableHTTPServerTransportOptions;
use mcp_sdk::shared::transport::Transport;
use mcp_sdk::types::{CallToolResult, RequestId};
use rt::abort::AbortController;
use rt::http::{HttpHeaders, IncomingMessage, Server, ServerResponse, create_server};
use rt::{LocalBoxFuture, Promise, Result, buffer, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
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
    in_flight: InFlight,
}

impl SessionToolsEndpoint {
    /// Abort every call in flight, stop listening and cut the connections, all before this returns. The promise resolves once
    /// the listener is closed.
    pub fn close(&self) -> Promise<()> {
        let controllers: Vec<Rc<AbortController>> = self.in_flight.borrow().values().cloned().collect();
        for controller in controllers {
            controller.abort();
        }
        self.in_flight.borrow_mut().clear();
        let closed = self.server.close();
        self.server.close_all_connections();
        rt::spawn(async move {
            let _ = closed.await;
        })
    }
}

/// `{ warn(message, detail?) }`: the host's logger, as the session tools use it.
pub trait SessionToolsLogger {
    fn warn(&self, message: &str, detail: Option<&Value>);
}

/// The current list of the scope's thread.
pub type ListForThread = Rc<dyn Fn(&SessionToolGrantScope) -> Rc<dyn SessionToolsListSource>>;

/// Runs one call as the scope's thread.
pub type InvokeAsThread = Rc<dyn Fn(SessionToolGrantScope, SessionToolInvocation) -> LocalBoxFuture<'static, Result<CallToolResult>>>;

/// What the endpoint serves with.
#[derive(Clone)]
pub struct SessionToolsEndpointOptions {
    pub credentials: Rc<SessionToolCredentials>,
    /// The thread's current list, read per request.
    pub list_for: ListForThread,
    /// Run one call as the scope's thread.
    pub invoke: InvokeAsThread,
    pub logger: Option<Rc<dyn SessionToolsLogger>>,
}

/// Start the listener on an ephemeral loopback port. Fails as `listen` does.
pub async fn start_session_tools_endpoint(options: SessionToolsEndpointOptions) -> Result<Rc<SessionToolsEndpoint>> {
    let in_flight = InFlight::default();
    let logger = options.logger.clone();
    let handler = Rc::new(Handler { options, in_flight: in_flight.clone(), port: Cell::new(0) });
    let serving = handler.clone();
    let server = create_server(move |req, res| {
        let (serving, logger, req, res) = (serving.clone(), logger.clone(), req.clone(), res.clone());
        rt::spawn(async move {
            if let Err(error) = serving.handle(&req, &res).await {
                if let Some(logger) = &logger {
                    logger.warn("session-tools endpoint: request failed", Some(&json!({ "error": error.to_string() })));
                }
                json_rpc_error(&res, 500, -32603, "Internal error", &[]);
            }
        })
        .detach();
    });
    server.listen((0, "127.0.0.1")).await?;
    let port = server.port();
    handler.port.set(port);
    // A provider keeps its connection alive between calls; never let that hold the host's exit.
    server.unref();
    Ok(Rc::new(SessionToolsEndpoint {
        url: format!("http://127.0.0.1:{port}{SESSION_TOOLS_ENDPOINT_PATH}"),
        denied_url: format!("http://127.0.0.1:{port}{SESSION_TOOLS_DENIED_PATH}"),
        server,
        in_flight,
    }))
}

/// See [`SessionToolsEndpoint::in_flight`].
type InFlight = Rc<RefCell<IndexMap<String, Rc<AbortController>>>>;

/// `<grantId>\0<type of the request id>:<request id>`.
fn key(grant_id: &str, request_id: &Value) -> String {
    format!("{grant_id}\0{}:{}", json::type_of(request_id), json::string(request_id))
}

fn json_rpc_error(res: &ServerResponse, status: i64, code: i64, message: &str, headers: &[(&str, &str)]) {
    if res.headers_sent() {
        res.end();
        return;
    }
    let headers: HttpHeaders = [("content-type", "application/json")].iter().chain(headers).copied().collect();
    // Fails only for a header Node refuses or a head already sent.
    let _ = res.write_head(status, headers);
    res.end_with(json::stringify(&json!({ "jsonrpc": "2.0", "error": { "code": code, "message": message }, "id": null })));
}

/// `None` for a body over [`MAX_BODY_BYTES`], whose request is destroyed: the iteration was left early.
async fn read_body(req: &IncomingMessage) -> Result<Option<Vec<u8>>> {
    let mut body: Vec<u8> = Vec::new();
    let mut chunks = req.as_readable().iter();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// The JSON-RPC ids a body's `notifications/cancelled` messages name.
fn cancelled_request_ids(body: &Value) -> Vec<&Value> {
    let messages = body.as_array().map_or(std::slice::from_ref(body), Vec::as_slice);
    messages
        .iter()
        .filter(|message| message.get("method").and_then(Value::as_str) == Some("notifications/cancelled"))
        .filter_map(|message| message.get("params")?.get("requestId"))
        .filter(|id| id.is_string() || id.is_number())
        .collect()
}

/// What every request is handled with.
struct Handler {
    options: SessionToolsEndpointOptions,
    in_flight: InFlight,
    port: Cell<u16>,
}

impl Handler {
    async fn handle(&self, req: &IncomingMessage, res: &ServerResponse) -> Result<()> {
        let url = req.url();
        let path = url.split('?').next().unwrap_or_default();
        if path == SESSION_TOOLS_DENIED_PATH {
            return self.serve_stateless(req, res, build_denied_mcp_server).await;
        }
        if path != SESSION_TOOLS_ENDPOINT_PATH {
            json_rpc_error(res, 404, -32601, "Not found", &[]);
            return Ok(());
        }
        let token = bearer_token(req.headers().0.get("authorization"));
        let Some(scope) = self.options.credentials.verify(token.as_deref()) else {
            req.resume();
            json_rpc_error(res, 401, -32001, "Unauthorized", &[]);
            return Ok(());
        };
        let Some(body) = read_message(req, res).await? else { return Ok(()) };
        for request_id in cancelled_request_ids(&body) {
            let call = self.in_flight.borrow().get(&key(&scope.grant_id, request_id)).cloned();
            if let Some(call) = call {
                call.abort();
            }
        }

        // Everything this request started ends with its connection.
        let connection = AbortController::new();
        let (closing, answer) = (connection.clone(), res.clone());
        res.on_close(move || {
            if !answer.writable_finished() {
                closing.abort();
            }
        });

        let source = (self.options.list_for)(&scope);
        let (invoke, in_flight) = (self.options.invoke.clone(), self.in_flight.clone());
        let invoke: InvokeSessionTool = Rc::new(move |invocation| {
            Box::pin(invoke_as(invoke.clone(), in_flight.clone(), scope.clone(), connection.clone(), invocation))
        });
        let mcp = build_session_tools_mcp_server(source, invoke);
        self.connect_and_handle(mcp.instance(), req, res, body).await
    }

    /// One JSON-RPC request through a fresh, stateless server.
    async fn connect_and_handle(&self, mcp: Rc<McpServer>, req: &IncomingMessage, res: &ServerResponse, body: Value) -> Result<()> {
        let port = self.port.get();
        let transport = StreamableHTTPServerTransport::new(StreamableHTTPServerTransportOptions {
            session_id_generator: None,
            enable_json_response: true,
            // A browser page cannot rebind a name onto this port and drive it.
            enable_dns_rebinding_protection: true,
            allowed_hosts: vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")],
            ..Default::default()
        });
        let (closing, server) = (transport.clone(), mcp.clone());
        res.on_close(move || {
            let (closing, server) = (closing.clone(), server.clone());
            rt::spawn(async move { closing.close().await }).detach();
            rt::spawn(async move { server.close().await }).detach();
        });
        mcp.connect(transport.clone()).await?;
        transport.handle_request(req, res, Some(body)).await;
        Ok(())
    }

    /// The inert server: POST only, a parsed body, nothing else read.
    async fn serve_stateless(&self, req: &IncomingMessage, res: &ServerResponse, build: impl FnOnce() -> Rc<McpServer>) -> Result<()> {
        let Some(body) = read_message(req, res).await? else { return Ok(()) };
        self.connect_and_handle(build(), req, res, body).await
    }
}

/// The parsed body of a POST; `None` once the request was refused.
async fn read_message(req: &IncomingMessage, res: &ServerResponse) -> Result<Option<Value>> {
    if req.method() != "POST" {
        // Stateless: no server-initiated stream, no session to delete.
        req.resume();
        json_rpc_error(res, 405, -32000, "Method not allowed.", &[("allow", "POST")]);
        return Ok(None);
    }
    let Some(raw) = read_body(req).await? else {
        json_rpc_error(res, 413, -32600, "Request too large", &[]);
        return Ok(None);
    };
    match json::parse(&buffer::into_utf8(raw)) {
        Ok(body) => Ok(Some(body)),
        Err(_) => {
            json_rpc_error(res, 400, -32700, "Parse error", &[]);
            Ok(None)
        }
    }
}

/// One call as `scope`'s thread, filed under its grant and request id while it runs; its connection's end aborts it.
async fn invoke_as(
    invoke: InvokeAsThread,
    in_flight: InFlight,
    scope: SessionToolGrantScope,
    connection: AbortController,
    invocation: SessionToolInvocation,
) -> Result<CallToolResult> {
    let call = Rc::new(AbortController::new());
    let (connection, provider) = (connection.signal(), invocation.signal.clone());
    let on_connection = connection.on_abort({
        let call = call.clone();
        move |_| call.abort()
    });
    let on_provider = provider.on_abort({
        let call = call.clone();
        move |_| call.abort()
    });
    let id = invocation.request_id.clone().map(|id: RequestId| key(&scope.grant_id, &id.into()));
    if let Some(id) = &id {
        in_flight.borrow_mut().insert(id.clone(), call.clone());
    }
    let result = invoke(scope, SessionToolInvocation { signal: call.signal(), ..invocation }).await;
    if let Some(id) = &id {
        let mut in_flight = in_flight.borrow_mut();
        if in_flight.get(id).is_some_and(|filed| Rc::ptr_eq(filed, &call)) {
            in_flight.shift_remove(id);
        }
    }
    connection.off(on_connection);
    provider.off(on_provider);
    result
}

#[cfg(test)]
#[path = "endpoint_test.rs"]
mod endpoint_test;
