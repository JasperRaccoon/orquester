//! Port of apps/daemon/src/boxes/temporary/routes.ts
//!
//! The temporary-box routes ([`temporary_box_routes`]), on both transports: thin calls into [`TemporaryBoxTools`], which applies
//! the ownership rule with the request's server-stamped principal ([`request_principal`]; none = a person). The box MCP tools
//! reach them through `DaemonApi::request`, which carries the calling chat's agent principal.
use fastify::{Fastify, Payload, Reply, RouteOptions};
use orq_agent_chat_2::agent_chat::tool_approvals::request_principal;
use orq_api_5::api_pkg::{BoxResponse, BoxSummary, TemporaryBoxDestroyReason, TemporaryBoxesResponse, temporary_box_routes};
use orq_boxes_temporary_1::boxes::temporary::tools::{BoxOutcome, TemporaryBoxTools};
use rt::Result;
use serde_json::json;
use std::rc::Rc;

/// A create carries a few short strings.
const CREATE_BODY_LIMIT: i64 = 16 * 1024;

fn send<T>(reply: &Reply, outcome: BoxOutcome<T>, body: impl FnOnce(T) -> Payload) -> Result<Payload> {
    match outcome {
        Err(refusal) => reply.code(refusal.status.into()).send(json!({ "code": refusal.code, "message": refusal.message })),
        Ok(value) => Ok(body(value)),
    }
}

fn box_response(summary: BoxSummary) -> Payload {
    Payload::json(&BoxResponse { r#box: summary })
}

/// List, create, read and destroy temporary boxes. A refusal answers `{code, message}` with its own status.
pub fn register_temporary_box_routes(app: &Fastify, tools: Rc<TemporaryBoxTools>) {
    let encoded = temporary_box_routes::box_(":id");
    let box_pattern = rt::uri::decode_uri_component(&encoded).unwrap_or(encoded);

    let list_tools = tools.clone();
    app.get(temporary_box_routes::LIST, move |request, reply| {
        let tools = list_tools.clone();
        async move {
            let thread_id = request.query_str("threadId").filter(|id| !id.is_empty());
            send(&reply, tools.list(&request_principal(&request), thread_id.as_deref()), |boxes| Payload::json(&TemporaryBoxesResponse { boxes }))
        }
    });

    let create_tools = tools.clone();
    app.post_with(temporary_box_routes::LIST, RouteOptions::body_limit(CREATE_BODY_LIMIT), move |request, reply| {
        let tools = create_tools.clone();
        async move {
            let body = request.body_value().unwrap_or_default();
            send(&reply, tools.create(&request_principal(&request), &body).await, box_response)
        }
    });

    let get_tools = tools.clone();
    app.get(&box_pattern, move |request, reply| {
        let tools = get_tools.clone();
        async move { send(&reply, tools.get(&request_principal(&request), request.param("id")), box_response) }
    });

    app.delete(&box_pattern, move |request, reply| {
        let tools = tools.clone();
        async move {
            // A repeated `reason` is a list, which is neither.
            let query = request.query();
            let reason = match query.get("reason") {
                Some(raw) => TemporaryBoxDestroyReason::from_name(raw),
                None if query.has("reason") => None,
                None => Some(TemporaryBoxDestroyReason::Agent),
            };
            let Some(reason) = reason else {
                return reply
                    .code(400)
                    .send(json!({ "code": "BOX_INVALID_REQUEST", "message": "reason must be agent or provisioning-failed." }));
            };
            send(&reply, tools.destroy(&request_principal(&request), request.param("id"), reason).await, box_response)
        }
    });
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
