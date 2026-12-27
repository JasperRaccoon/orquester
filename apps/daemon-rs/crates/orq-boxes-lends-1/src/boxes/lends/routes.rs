//! Port of apps/daemon/src/boxes/lends/routes.ts
//!
//! The account-lend routes (`account_lend_routes`), on both transports: thin calls into [`AccountLends`], which applies the ownership rule with the
//! request's server-stamped principal (`request_principal`; none = a person). The MCP tools reach them through `DaemonApi::request`, which carries the
//! calling chat's agent principal. No route returns a token.
use super::service::{AccountLendError, AccountLends};
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use orq_agent_chat_2::agent_chat::tool_approvals::request_principal;
use orq_api_5::api_pkg::account_lend_routes;
use rt::Result;
use serde::Serialize;
use serde_json::json;
use std::rc::Rc;

/// A lend carries a few short strings.
const BODY_LIMIT: i64 = 16 * 1024;

/// The route builders percent-encode their ids; fastify wants the placeholders themselves.
fn pattern(path: &str) -> String {
    rt::uri::decode_uri_component(path).unwrap_or_else(|_| path.to_owned())
}

type Lends = Rc<dyn Fn() -> Option<Rc<AccountLends>>>;

async fn answer<T: Serialize>(reply: Reply, lends: &Lends, call: impl AsyncFnOnce(Rc<AccountLends>) -> Result<T>) -> Result<Payload> {
    let Some(service) = lends() else {
        let message = "Lending is not available yet: the daemon is still starting.";
        return reply.code(503).send(json!({ "code": "BOXES_DISABLED", "message": message }));
    };
    match call(service).await {
        Ok(value) => Ok(Payload::json(&value)),
        Err(error) => match error.downcast_ref::<AccountLendError>() {
            Some(refusal) => reply.code(refusal.status).send(json!({ "code": refusal.code, "message": refusal.message })),
            None => Err(error),
        },
    }
}

/// `lends` is read per request: the service is built once the broker exists.
pub fn register_account_lend_routes(app: &Fastify, lends: Rc<dyn Fn() -> Option<Rc<AccountLends>>>) {
    let box_ = pattern(&account_lend_routes::box_(":id"));
    let body = |request: &Request| request.body_value().unwrap_or_default();

    let list = lends.clone();
    app.get(account_lend_routes::ALL, move |request, reply| {
        let lends = list.clone();
        async move { answer(reply, &lends, async |service| service.list(&request_principal(&request))).await }
    });

    let lend = lends.clone();
    app.post_with(&box_, RouteOptions::body_limit(BODY_LIMIT), move |request, reply| {
        let lends = lend.clone();
        async move { answer(reply, &lends, async |service| service.lend(&request_principal(&request), request.param("id"), &body(&request)).await).await }
    });

    let end_all = lends.clone();
    app.delete(&box_, move |request, reply| {
        let lends = end_all.clone();
        async move {
            let thread_id = request.query_str("threadId").filter(|id| !id.is_empty());
            answer(reply, &lends, async |service| service.end_all(&request_principal(&request), request.param("id"), thread_id.as_deref()).await).await
        }
    });

    let preview = lends.clone();
    app.post_with(&pattern(&account_lend_routes::preview(":id")), RouteOptions::body_limit(BODY_LIMIT), move |request, reply| {
        let lends = preview.clone();
        async move { answer(reply, &lends, async |service| service.preview(&request_principal(&request), request.param("id"), &body(&request)).await).await }
    });

    app.delete(&pattern(&account_lend_routes::lend(":id", ":lendId")), move |request, reply| {
        let lends = lends.clone();
        async move {
            let ended = async |service: Rc<AccountLends>| service.end_one(&request_principal(&request), request.param("id"), request.param("lendId")).await;
            answer(reply, &lends, ended).await
        }
    });
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
