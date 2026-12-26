//! Port of apps/daemon/src/mcp/server.ts
use super::executor::{CallEnv, ExecutorDeps, ToolCall, audience_description, audience_schema, audience_shape, execute_tool_call};
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use mcp_sdk::server::ServerOptions;
use mcp_sdk::server::mcp::{McpServer, ToolConfig};
use mcp_sdk::server::streamable_http::StreamableHTTPServerTransport;
use mcp_sdk::server::web_standard_streamable_http::StreamableHTTPServerTransportOptions;
use mcp_sdk::shared::transport::Transport;
use mcp_sdk::types::{CallToolRequestSchema, CallToolResult, ErrorCode, Implementation, McpError, Meta};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, Audience, ToolCaller};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::abort::{AbortController, AbortSignal};
use rt::{console, json};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::rc::Rc;
use zod::mcp::object_from_shape;

pub use orq_mcp_1::mcp::result::argument_problems;

/// 16 MiB: room for inline base64 attachments (spec §8.2).
const MCP_BODY_LIMIT: i64 = 16 * 1024 * 1024;

/// What [`register_mcp`] needs. Both functions are given the request's `Authorization` header.
#[derive(Clone)]
pub struct McpDeps {
    /// Built per request with the caller's own `Authorization` header, so every daemon call is authorised as the caller (spec §4.2).
    pub create_api: Rc<dyn Fn(Option<&str>) -> Rc<dyn DaemonApi>>,
    /// The external principal's `credentialId` for an authenticated request (`principal.rs` `external_credential_id`): every daemon call
    /// a tool makes acts as `{kind: "external", credentialId}`. Absent: `{kind: "external"}` without one.
    pub credential_id: Option<Rc<dyn Fn(Option<&str>) -> Option<String>>>,
}

impl McpDeps {
    /// `{ createApi }` alone.
    pub fn new(create_api: impl Fn(Option<&str>) -> Rc<dyn DaemonApi> + 'static) -> Self {
        Self { create_api: Rc::new(create_api), credential_id: None }
    }
}

/// 3.0.0: the unified catalog (design 2026-10-15 §11): 41 tools, renamed and merged from the 72-tool 2.x surface.
pub const SERVER_VERSION: &str = "3.0.0";

/// ≤ 2 KB: Claude Code truncates server instructions around there (and surfaces them only with tool search on), so every load-bearing rule
/// is also in the description of the tool it governs. Every tool it names is an external catalog tool.
pub const SERVER_INSTRUCTIONS: &str = r#"Orquester MCP drives Orquester's agent chats (Claude Code, Codex, OpenCode, Grok) like its GUI. A session is a tab: an agent chat, or a terminal (listed and closable only). Address sessions by sessionId (list_sessions) and projects by absolute path or "workspace/project" (list_projects). list_agents gives the valid agents, models, options, permission modes and accounts for create_session and update_session.
create_session opens a chat (or resumes one from list_conversations), optionally with a first prompt. send_message talks to a chat: reply "wait" (default) returns the reply of the turn it causes, queued behind a working chat; reply "none" returns at once, steering a working chat. get_session shows status, pending requests, plan, lineage and context; read_transcript what was said and done; read_tool_output a tool row's whole output; get_turn_diff a turn's diff; search_sessions searches chats. respond_to_request answers (or dismisses) a question or decides a tool approval. control_session interrupts, stops, compacts, rewinds or closes. fork_session branches a chat; merge_back_session sends a fork's result back. wait_for_session blocks until a session needs you: pass its cursor back as `after`; never poll. Attachments are inline ({path} in the sandbox or {name, base64}).
Read only: read_file, get_git_state, get_usage (percentages are % used). Notes: list_todos, update_todos, list_saved_prompts, update_saved_prompts. notify_user pushes to the user's devices.
Workflows: list_workflow_block_types first, then create_workflow (dryRun validates); edit with update_workflow ops (revision from get_workflow); preview_expression checks a {{ }} template; run_workflow takes the revision; get_workflow_runs shows runs. Agent profiles (each CLI's MCP servers, skills, plugins, hooks, commands, instructions): get_agent_profile, then edit_agent_profile; secret values are write-only. Desktops: get_desktops, control_desktop.
Errors carry a code (SESSION_BUSY, PENDING_REQUEST, INVALID_ARGUMENT…) and a message naming the fix."#;

/// A tool's highest chat tier, as `_meta` reports it (a per-call tier reports its widest: Admin).
fn meta_tier(tool: &AnyOrquesterTool) -> &'static str {
    tool.tier.fixed().map_or("admin", |tier| tier.as_str())
}

/// A per-request `McpServer` with every external tool, in tools/list order, bound to the caller's [`DaemonApi`]. The registrations are what
/// `tools/list` serves; `tools/call` is our own handler, installed over the SDK's through its public `server.set_request_handler`: the SDK
/// answers an argument the schema refuses with its own text, outside spec §4.5's envelope. Ours parses the arguments once (defaults applied; an
/// unknown key refused; no `arguments` at all is `{}`), answers a refusal as INVALID_ARGUMENT naming the fields, and turns anything `run` throws
/// into a coded isError result. An unknown tool is deliberately the JSON-RPC InvalidParams error (−32602), as the MCP spec has it: SDK 1.29's own
/// handler raises the same error but catches it into an `isError` tool result. What else that handler checks is skipped on purpose: a tool's
/// `enabled` flag (no tool is ever disabled), task support and output schemas (no tool declares either).
fn build_server(deps: &McpDeps, authorization: Option<&str>, signal: AbortSignal) -> rt::Result<Rc<McpServer>> {
    let info = Implementation { name: "orquester".to_owned(), version: SERVER_VERSION.to_owned(), ..Default::default() };
    let server = McpServer::new(info, ServerOptions { instructions: Some(SERVER_INSTRUCTIONS.to_owned()), ..Default::default() });
    let api = (deps.create_api)(authorization);
    let credential_id = deps.credential_id.as_ref().and_then(|credential_id| credential_id(authorization)).filter(|id| !id.is_empty());
    let principal = CallerPrincipal::External { credential_id };
    let mut tools: HashMap<String, AnyOrquesterTool> = HashMap::new();
    for tool in catalog_for(Audience::External).iter() {
        tools.insert(tool.name.clone(), tool.clone());
        // Match tools/list's additionalProperties:false; reject misspelled keys instead of silently taking defaults.
        let shape = audience_shape(tool, Audience::External);
        // The SDK lists an empty shape as a bare `{type: "object"}`; the strict object keeps additionalProperties:false.
        let input_schema = if shape.is_empty() { audience_schema(tool, Audience::External) } else { object_from_shape(&shape) };
        let meta = [("orquester/tier", meta_tier(tool)), ("orquester/toolset", tool.toolset.as_str())];
        let config = ToolConfig {
            title: Some(tool.title.clone()),
            description: Some(audience_description(tool, Audience::External)),
            input_schema: Some(input_schema),
            annotations: Some(tool.annotations.into()),
            _meta: Some(Meta::from_iter(meta.map(|(key, value)| (key.to_owned(), value.into())))),
            ..Default::default()
        };
        // Never invoked: the tools/call handler below replaces the SDK's.
        server.register_tool(&tool.name, config, |_args, _extra| async { Ok(CallToolResult::default()) })?;
    }
    server.server.set_request_handler(CallToolRequestSchema, move |request, _extra| {
        let tool = tools.get(&request.params.name).cloned();
        let env = CallEnv { caller: ToolCaller::External, api: api.clone(), signal: signal.clone(), principal: Some(principal.clone()) };
        async move {
            // The name is the caller's text, of any length: quoted back capped, as every refusal quotes a caller's value.
            let Some(tool) = tool else {
                let name = clip_text(&request.params.name, MAX_ECHO_CHARS);
                return Err(McpError::new(ErrorCode::InvalidParams, format!("Tool {name} not found")).into());
            };
            let call = ToolCall::new(tool.name.as_str(), request.params.arguments.map(Value::Object));
            Ok(execute_tool_call(&ExecutorDeps::default(), call, env).await)
        }
    })?;
    Ok(server)
}

/// Mount `POST /mcp` (Streamable HTTP, stateless, JSON responses); GET and DELETE answer 405. The caller registers this ONLY on the HTTP
/// transport, behind the global bearer hook: the unix socket is unauthenticated.
pub fn register_mcp(app: &Fastify, deps: McpDeps) {
    app.post_with("/mcp", RouteOptions::body_limit(MCP_BODY_LIMIT), move |request, reply| {
        let deps = deps.clone();
        async move { answer(&deps, &request, &reply).await }
    });
    // No sessions and no server-initiated stream: answer the MCP spec's 405 rather than the daemon's JSON 404.
    app.get("/mcp", not_allowed);
    app.delete("/mcp", not_allowed);
}

/// What the SDK's own stateless examples answer for the two methods a stateless server does not serve.
async fn not_allowed(_request: Request, reply: Reply) -> rt::Result<Payload> {
    let body = json!({ "jsonrpc": "2.0", "error": { "code": -32000, "message": "Method not allowed." }, "id": null });
    reply.code(405).header("allow", "POST").send(body)
}

async fn answer(deps: &McpDeps, request: &Request, reply: &Reply) -> rt::Result<()> {
    let raw = reply.raw();
    // A client gone before this point has had its 'close' already, and it never fires again: nothing would abort a wait started for it, and
    // nothing will read the answer. Do no work for it (hijacked, so Fastify sends nothing either).
    if raw.destroyed() {
        reply.hijack();
        return Ok(());
    }
    let ctrl = AbortController::new(); // aborts in-flight waits when the client goes away
    let server = build_server(deps, request.header("authorization").as_deref(), ctrl.signal())?;
    // The transport answers 406 unless Accept lists both application/json and text/event-stream. No session id generator: stateless.
    let transport =
        StreamableHTTPServerTransport::new(StreamableHTTPServerTransportOptions { enable_json_response: true, ..Default::default() });
    reply.hijack();
    let (gone, gone_server) = (transport.clone(), server.clone());
    raw.on_close(move || {
        ctrl.abort();
        let (transport, server) = (gone.clone(), gone_server.clone());
        rt::spawn(async move { transport.close().await }).detach();
        rt::spawn(async move { server.close().await }).detach();
    });
    match server.connect(transport.clone()).await {
        Ok(()) => transport.handle_request(request.raw(), raw, request.body_value()).await,
        Err(error) => {
            console::error(&format!("[mcp] request failed {error:?}"));
            if !raw.headers_sent() {
                raw.write_head(500, [("content-type", "application/json")])?;
            }
            let body = json!({ "jsonrpc": "2.0", "error": { "code": -32603, "message": "Internal error" }, "id": null });
            raw.end_with(json::stringify(&body));
        }
    }
    Ok(())
}
