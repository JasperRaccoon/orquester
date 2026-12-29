//! Port of apps/daemon/src/agent-tools/routes.ts
//!
//! Agent tools routes, both transports; remote HTTP's bearer hook guards them like every `/api` route:
//!
//! - `GET /api/agent-tools` → `AgentToolsResponse` (Settings › Agent tools: the grants);
//! - `DELETE /api/agent-tools/grants[?threadId=]` → `RevokeAgentToolGrantsResponse` (Revoke all);
//! - `DELETE /api/agent-tools/grants/:id` → 204 (404 `GRANT_NOT_FOUND`);
//! - `GET agent_chat_routes::agent_tools(id)` → `ThreadAgentToolsResponse` (the Tools chip).
//!
//! There are no toolset settings to write: every chat tool is on in every chat (older builds' `PUT` routes are gone: 404). Every write is the
//! user's: a request carrying an agent or external principal is refused 403 `PERMISSION_DENIED`. Refusals answer `{error: {code, message}}`.
use super::approval_port::AgentToolsRuntime;
use super::service::AgentToolsError;
use fastify::{Fastify, Payload, Reply, Request};
use orq_agent_chat_2::agent_chat::tool_approvals::{ToolApprovalRouteDeps, register_tool_approval_routes, request_principal};
use orq_api_5::api_pkg::{CallerPrincipal, RevokeAgentToolGrantsResponse, agent_tools_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::agent_chat_routes;
use rt::{Error, Result};
use serde_json::json;
use std::rc::Rc;

/// The path of a route with `:params` in it.
fn pattern(path: &str) -> String {
    rt::uri::decode_uri_component(path).expect("a route path decodes")
}

fn refuse(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    reply.code(status).send_json(&json!({ "error": { "code": code, "message": message } }))
}

/// The store's refusal as it is worded; any other error is thrown on.
fn fail(reply: &Reply, error: Error) -> Result<Payload> {
    match error.downcast_ref::<AgentToolsError>() {
        Some(refusal) => refuse(reply, refusal.status, refusal.code.as_str(), &refusal.message),
        None => Err(error),
    }
}

const NOT_A_PERSON: &str = "Only a person revokes agent tool grants.";

fn is_person(request: &Request) -> bool {
    matches!(request_principal(request), CallerPrincipal::User)
}

/// Every route of the runtime: the approval cards' and agent tools'.
pub fn register_agent_tools_runtime_routes(app: &Fastify, runtime: &Rc<AgentToolsRuntime>) {
    let this = runtime.clone();
    let is_chat_session = Rc::new(move |id: &str| this.is_chat_session(id));
    register_tool_approval_routes(app, ToolApprovalRouteDeps { registry: runtime.approvals.clone(), is_chat_session });
    {
        let tools = runtime.tools.clone();
        app.get(agent_tools_routes::SETTINGS, move |_, _| {
            let tools = tools.clone();
            async move { Ok(Payload::json(&tools.settings_view())) }
        });
    }
    {
        let tools = runtime.tools.clone();
        app.delete(agent_tools_routes::GRANTS, move |request, reply| {
            let tools = tools.clone();
            async move {
                if !is_person(&request) {
                    return refuse(&reply, 403, "PERMISSION_DENIED", NOT_A_PERSON);
                }
                let thread_id = request.query_str("threadId").filter(|id| !id.is_empty());
                match tools.revoke_grants(thread_id.as_deref()) {
                    Ok(revoked) => Ok(Payload::json(&RevokeAgentToolGrantsResponse { revoked })),
                    Err(error) => fail(&reply, error),
                }
            }
        });
    }
    {
        let tools = runtime.tools.clone();
        // The helper encodes its parameter, so `:grantId` needs the decoding.
        app.delete(&pattern(&agent_tools_routes::grant(":grantId")), move |request, reply| {
            let tools = tools.clone();
            async move {
                if !is_person(&request) {
                    return refuse(&reply, 403, "PERMISSION_DENIED", NOT_A_PERSON);
                }
                match tools.revoke_grant(&request.param("grantId")) {
                    Ok(()) => reply.code(204).send(()),
                    Err(error) => fail(&reply, error),
                }
            }
        });
    }
    let runtime = runtime.clone();
    app.get(&pattern(&agent_chat_routes::agent_tools(":id")), move |request, reply| {
        let runtime = runtime.clone();
        async move {
            let id = request.param("id");
            let Some(info) = runtime.thread_info(&id) else { return refuse(&reply, 404, "THREAD_NOT_FOUND", "No chat session with that id.") };
            Ok(Payload::json(&runtime.tools.thread_view(&id, &info)))
        }
    });
}
