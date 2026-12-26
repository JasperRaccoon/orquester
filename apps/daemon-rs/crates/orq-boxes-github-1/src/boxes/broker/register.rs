//! Port of apps/daemon/src/boxes/broker/register.ts
//!
//! The token broker's two entry points (spec 2026-10-19 boxes §7):
//!
//! - [`register_token_broker`]: the box → host `token.get` request (`orq-agent token …` in a box). The box's identity is the
//!   authenticated link's, never a field of the request, and its `minValidSeconds` is lowered to `BOX_MAX_MIN_VALID_SECONDS`.
//! - [`register_token_broker_routes`]: `POST box_routes::INTERNAL_TOKEN`, for the agent host at spawn time and on Codex
//!   `account/chatgptAuthTokens/refresh`. SOCKET-ONLY, like the reply-subscription routes: the daemon calls it with the unix-socket
//!   app alone, never with the remote HTTP app, so no remote client can ask for an agent token.
//!
//! Both cap a wait at [`TOKEN_REQUEST_MAX_WAIT_MS`] on top of the caller's own signal.
use super::broker::{AgentTokenError, BOX_MAX_MIN_VALID_SECONDS, parse_token_request};
use fastify::{Fastify, Fields, Payload, Reply};
use orq_api_5::api_pkg::box_routes;
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, BoxHub};
use rt::abort::{AbortController, AbortSignal};
use rt::{Result, json};
use serde_json::{Map, Value, json};
use std::rc::Rc;

/// Longest a token request waits for a host CLI to renew a held account's login.
pub const TOKEN_REQUEST_MAX_WAIT_MS: i64 = 10 * 60_000;

/// Answers `token.get` on the hub, with `BoxHub::handle_raw`: a box's params are untrusted shapes that `parse_token_request` checks,
/// and its refusal (an `AgentTokenError`) is the answer.
pub fn register_token_broker(hub: &dyn BoxHub, broker: Rc<dyn AgentTokenBroker>) {
    hub.handle_raw(
        "token.get",
        Rc::new(move |context, params, signal| {
            let broker = broker.clone();
            Box::pin(async move {
                // The box id is the link's, and a box never asks for more life than a fresh token has (a refresh on every call).
                let mut request = Map::new();
                for key in ["agent", "accountId", "minValidSeconds", "rejectedAccessToken"] {
                    if let Some(value) = params.get(key) {
                        request.insert(key.to_owned(), value.clone());
                    }
                }
                if let Some(seconds) = request.get("minValidSeconds").and_then(json::num) {
                    request.insert("minValidSeconds".to_owned(), json::number(seconds.min(BOX_MAX_MIN_VALID_SECONDS as f64)));
                }
                request.insert("boxId".to_owned(), context.box_id.into());
                let request = parse_token_request(&Value::Object(request))?;
                let signal = AbortSignal::any(&[signal, AbortSignal::timeout(TOKEN_REQUEST_MAX_WAIT_MS)]);
                Ok(json::to_value(&broker.get_token(request.into(), signal).await?))
            })
        }),
    );
}

fn send_refusal(reply: &Reply, error: &AgentTokenError) -> Result<Payload> {
    reply.code(error.status).send_json(&json!({ "code": error.code, "message": error.message }))
}

/// Register on the unix-socket app ONLY.
pub fn register_token_broker_routes(app: &Fastify, broker: Rc<dyn AgentTokenBroker>) {
    app.post(box_routes::INTERNAL_TOKEN, move |request, reply| {
        let broker = broker.clone();
        async move {
            reply.header("Cache-Control", "no-store");
            let parsed = match parse_token_request(&request.body_value().unwrap_or_default()) {
                Ok(parsed) => parsed,
                Err(error) => return send_refusal(&reply, &error),
            };
            // The caller going away ends the wait. `close` on the response, not the request: a request's `close` fires as soon as its
            // body has been read.
            let gone = AbortController::new();
            let on_close = {
                let (gone, closed) = (gone.clone(), reply.clone());
                reply.raw().once_close(move || {
                    if !closed.raw().writable_ended() {
                        gone.abort();
                    }
                })
            };
            let signal = AbortSignal::any(&[gone.signal(), AbortSignal::timeout(TOKEN_REQUEST_MAX_WAIT_MS)]);
            let result = match broker.get_token(parsed.into(), signal).await {
                Ok(grant) => Ok(Payload::json(&grant)),
                Err(error) => match error.downcast_ref::<AgentTokenError>() {
                    Some(refused) => send_refusal(&reply, refused),
                    None => {
                        // Anything else may carry file-system detail: answer generically.
                        request.log().warn_with(Fields::new().set("err", error.name()), "token broker request failed");
                        reply.code(500).send_json(&json!({ "code": "TOKEN_UNAVAILABLE", "message": "The token broker failed." }))
                    }
                },
            };
            on_close.off();
            result
        }
    });
}

#[cfg(test)]
#[path = "register_test.rs"]
mod register_test;
