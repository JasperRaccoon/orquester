//! Port of apps/daemon/src/session-tools/route.ts
//!
//! Session tools: the daemon's socket-only route (design §1.1), `POST /api/agent-host/session-tools/call`: the in-chat transport of the unified
//! catalog (design 2026-10-15 §3.3). Every call runs through THE executor (`mcp/executor.rs`) over the catalog's chat tools, as a `Thread` caller
//! built here from the thread's own tab and head: its title, permission mode, whether its running turn plans, the workflow-owned trait (owner +
//! lineage walk) and the exchange (`caused_by` of its running turn). Never from the arguments.
//!
//! Registered ONLY on the unix-socket app, never on remote HTTP. The socket is trusted local control, yet a call acts as a thread, so the route also
//! requires the agent host's own bearer (the 0600 `agent-host.token` the daemon already authenticates to the host with): only the host, which
//! resolved the thread from a credential the provider could not forge, may say which thread is calling. Everything else in the handler's context
//! (project, cwd, provider) is read from the thread's own tab record here, never from the request's tool arguments.
use super::legacy_aliases::chat_tool_by_name;
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use mcp_sdk::types::CallToolResult;
use orq_agent_host_support_1::agent_host::host_protocol::{SessionToolCallRequest, daemon_routes_for_host};
use orq_api_5::api_pkg::BoxPathMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{InteractionMode, ThreadHeadQuery};
use orq_boxes_service_2::session_tools::manifest::KNOWLEDGE_WORKER_TOOLS;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_knowledge_1::knowledge::visibility::KNOWLEDGE_WORKER_OWNER_KIND;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::to_safe_tool_error;
use orq_mcp_2::mcp::addressing::canonical_project;
use orq_mcp_4::mcp::reads::{list_sessions, read_thread_head};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, RefreshCaller, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ApprovalPort, Audience, NowFn, ThreadCaller, ToolCaller};
use orq_mcp_gate_1::mcp::gate::scope::is_workflow_owned;
use orq_mcp_gate_1::mcp::gate::turn_policy::exchange_of_turn;
use orq_session_tools_1::session_tools::contract::SessionSecretRequests;
use rt::abort::AbortController;
use rt::promise::Deferred;
use rt::{Promise, Result, crypto, json, str16};
use serde_json::{Value, json};
use std::rc::Rc;

/// 16 MiB, as the external `/mcp` route: room for an inline page or image argument.
const SESSION_TOOL_BODY_LIMIT: i64 = 16 * 1024 * 1024;

/// What the route derives about a thread from the daemon's own records.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionToolThread {
    pub project_path: String,
    pub cwd: String,
    /// The path map of the box its CLI runs in, when that box's is not identity (a Windows project box).
    pub box_paths: Option<BoxPathMap>,
    /// The project box its CLI runs in, when it runs in one.
    pub project_box_id: Option<String>,
    pub agent_id: AgentAdapterId,
    /// The tab's `owner.kind`, when it has one (`"workflow"`, `"knowledge-indexer"`, …).
    pub owner_kind: Option<String>,
}
impl SessionToolThread {
    /// `{ projectPath, cwd, agentId }`: a thread on the host, owned by nobody.
    pub fn new(project_path: impl Into<String>, cwd: impl Into<String>, agent_id: AgentAdapterId) -> Self {
        Self { project_path: project_path.into(), cwd: cwd.into(), box_paths: None, project_box_id: None, agent_id, owner_kind: None }
    }
}

/// What [`register_session_tools_route`] needs.
#[derive(Clone)]
pub struct SessionToolRouteDeps {
    /// `(authorization)`: true only for the agent host's own bearer.
    pub authorize_host: Rc<dyn Fn(Option<&str>) -> bool>,
    /// The thread's chat tab, or `None` when the daemon has none (a closed or unknown thread).
    pub resolve_thread: Rc<dyn Fn(&str) -> Option<SessionToolThread>>,
    /// The daemon's in-process API for handlers; `None` while it does not exist yet.
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
    /// The chat tools by name (default: the catalog's `chat` audience, then the legacy aliases, spec §14.1).
    pub lookup: Option<Rc<dyn Fn(&str) -> Option<AnyOrquesterTool>>>,
    /// Cards and grants. `None`: the daemon's wiring (`executor_ports`); `Some(None)` (TS `null`): every card is refused.
    pub approvals: Option<Option<Rc<dyn ApprovalPort>>>,
    /// The daemon's secret requests (`request_secret`); absent where none is wired.
    pub secret_requests: Option<Rc<dyn SessionSecretRequests>>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<NowFn>,
}
impl SessionToolRouteDeps {
    /// Only what is required; the defaults for the rest.
    pub fn new(
        authorize_host: impl Fn(Option<&str>) -> bool + 'static,
        resolve_thread: impl Fn(&str) -> Option<SessionToolThread> + 'static,
        api: impl Fn() -> Option<Rc<dyn DaemonApi>> + 'static,
    ) -> Self {
        Self {
            authorize_host: Rc::new(authorize_host),
            resolve_thread: Rc::new(resolve_thread),
            api: Rc::new(api),
            lookup: None,
            approvals: None,
            secret_requests: None,
            now: None,
        }
    }
}

/// The calling chat as the gate judges it, read NOW from its tab and its head (§3.2 `ToolCaller`): the project canonical when it is one, else "" (no
/// own project: every target is "other"; the contract's `project_path`). Fails with a `ToolError` `THREAD_NOT_FOUND` when no tab has the thread, or
/// with the read's own error.
pub async fn build_thread_caller(
    api: &dyn DaemonApi,
    thread_id: &str,
    thread: &SessionToolThread,
    call_id: &str,
    delivered: Option<Promise<bool>>,
) -> Result<ThreadCaller> {
    // The thread's head, never its whole snapshot: this runs on every session-tool call.
    let query = ThreadHeadQuery::default();
    let (sessions, own_head) = rt::promise::finish2(list_sessions(api, None), read_thread_head(api, thread_id, &query)).await?;
    let Some(tab) = sessions.iter().find(|session| session.id == thread_id) else {
        return Err(ToolError::new("THREAD_NOT_FOUND", "This chat thread is no longer open.").into());
    };
    let project = if thread.project_path.is_empty() { None } else { canonical_project(api, &thread.project_path).await };
    // Canonical project root, or "" when the tab's path is no (longer a) project: no own project.
    let (project_path, workspace) = project.map(|project| (project.canonical, project.workspace)).unwrap_or_default();
    Ok(ThreadCaller {
        thread_id: thread_id.to_owned(),
        title: tab.title.clone(),
        project_path,
        workspace,
        cwd: thread.cwd.clone(),
        box_paths: thread.box_paths.clone(),
        project_box_id: json::non_empty(thread.project_box_id.as_deref()).map(str::to_owned),
        agent_id: thread.agent_id,
        call_id: call_id.to_owned(),
        runtime_mode: own_head.head.runtime_mode,
        // The snapshot's running turn, as the head carries it.
        planning: own_head.interaction_mode == InteractionMode::Plan,
        workflow_owned: is_workflow_owned(&sessions, thread_id),
        exchange: exchange_of_turn(own_head.running_turn.as_ref()),
        delivered,
    })
}

/// A string of 1 to 256 characters.
fn short_text(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|text| !text.is_empty() && str16::len(text) <= 256)
}

fn parse_body(body: &Value) -> Option<SessionToolCallRequest> {
    // An array is no request either: it has none of these.
    let record = body.as_object()?;
    let thread_id = short_text(record.get("threadId"))?.to_owned();
    let name = short_text(record.get("name"))?.to_owned();
    Some(SessionToolCallRequest {
        thread_id,
        call_id: short_text(record.get("callId")).map_or_else(|| format!("call-{}", crypto::random_uuid()), str::to_owned),
        name,
        arguments: record.get("arguments").cloned(),
    })
}

fn refuse(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    reply.code(status).send_json(&json!({ "code": code, "message": message }))
}

/// `POST daemon_routes_for_host::SESSION_TOOL_CALL`, on the unix-socket app alone.
pub fn register_session_tools_route(app: &Fastify, deps: SessionToolRouteDeps) {
    let deps = Rc::new(deps);
    app.post_with(daemon_routes_for_host::SESSION_TOOL_CALL, RouteOptions::body_limit(SESSION_TOOL_BODY_LIMIT), move |request, reply| {
        let deps = deps.clone();
        async move { call_session_tool(&deps, &request, &reply).await }
    });
}

async fn call_session_tool(deps: &SessionToolRouteDeps, request: &Request, reply: &Reply) -> Result<Payload> {
    if !(deps.authorize_host)(request.header("authorization").as_deref()) {
        return refuse(reply, 401, "UNAUTHORIZED", "Only the agent host may call session tools.");
    }
    let Some(call) = request.body_value().as_ref().and_then(parse_body) else {
        return refuse(reply, 400, "INVALID_ARGUMENT", "threadId and name are required.");
    };
    let Some(thread) = (deps.resolve_thread)(&call.thread_id) else {
        return refuse(reply, 404, "THREAD_NOT_FOUND", "No chat thread with that id.");
    };
    // A Knowledge Graph worker chat reads untrusted entry text: whatever its manifest advertised (a fallback, a degraded read), it may call its two
    // worker tools and nothing else.
    if thread.owner_kind.as_deref() == Some(KNOWLEDGE_WORKER_OWNER_KIND) && !KNOWLEDGE_WORKER_TOOLS.contains(&call.name.as_str()) {
        let message = format!("Session tool {} not found.", str16::slice(&call.name, 0, 100));
        return reply.code(200).send_json(&to_safe_tool_error(&ToolError::new("TOOL_NOT_FOUND", message).into()));
    }
    let Some(api) = (deps.api)() else {
        return refuse(reply, 503, "UNAVAILABLE", "The daemon is still starting.");
    };
    // The host dropping the connection (the provider cancelled the call, the turn was interrupted, the session ended) cancels the handler. 'close'
    // also fires after a sent reply, where the abort is harmless.
    let controller = AbortController::new();
    // Whether the result reached the host: a tool that hands out something once (`request_secret`) reports its outcome truthfully by it.
    let mark_delivered = Deferred::<bool>::new();
    let delivered = mark_delivered.promise();
    {
        let mark_delivered = mark_delivered.clone();
        reply.raw().on_finish(move || {
            mark_delivered.resolve(true);
        });
    }
    {
        let (mark_delivered, controller, raw) = (mark_delivered.clone(), controller.clone(), reply.raw().clone());
        reply.raw().on_close(move || {
            if !raw.writable_finished() {
                controller.abort();
            }
            mark_delivered.resolve(raw.writable_finished());
        });
    }
    let thread = Rc::new(thread);
    let lookup = deps.lookup.clone();
    let refresh_caller: RefreshCaller = {
        let (api, thread, delivered) = (api.clone(), thread.clone(), delivered.clone());
        Rc::new(move |before| {
            let (api, thread, delivered) = (api.clone(), thread.clone(), delivered.clone());
            Box::pin(async move { build_thread_caller(&*api, &before.thread_id, &thread, &before.call_id, Some(delivered)).await })
        })
    };
    let executor = ExecutorDeps {
        lookup: Some(Rc::new(move |name, audience| {
            if audience != Audience::Chat {
                return None;
            }
            lookup.as_ref().map_or_else(|| chat_tool_by_name(name, None), |lookup| lookup(name))
        })),
        approvals: deps.approvals.clone(),
        refresh_caller: Some(refresh_caller),
        secret_requests: deps.secret_requests.clone(),
        now: deps.now.clone(),
        new_id: None,
    };
    let result: CallToolResult = match build_thread_caller(&*api, &call.thread_id, &thread, &call.call_id, Some(delivered)).await {
        Ok(caller) => {
            let env = CallEnv { caller: ToolCaller::Thread(caller), api, signal: controller.signal(), principal: None };
            execute_tool_call(&executor, ToolCall { name: call.name, arguments: call.arguments }, env).await
        }
        // The caller could not be read (the thread closed, the host restarting): a coded result.
        Err(error) => to_safe_tool_error(&error).into(),
    };
    if controller.signal().aborted() {
        // Nobody is left to read it.
        mark_delivered.resolve(false);
        return reply.code(499).send(());
    }
    reply.code(200).send_json(&result)
}

#[cfg(test)]
#[path = "route_test.rs"]
mod route_test;
