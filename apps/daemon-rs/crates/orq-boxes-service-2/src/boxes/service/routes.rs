//! Port of apps/daemon/src/boxes/service/routes.ts
//!
//! The plugin's HTTP routes (`box_routes`): boxes, setup logs, kinds, providers and their offers, Windows images, the connection route and the Blacksmith
//! setup. Registered on both transports like the other plugin routes; the bearer hook gates the remote one. While the plugin is off everything but reads
//! and destroying a box answers 409 `BOXES_DISABLED`. Refusals are `{ code, message }` and never carry a secret. (The box-authenticated
//! `agent_binary`/`connect` routes are the hub's; the config-changes routes are the sync module's.)
use super::BoxService;
use fastify::{Fastify, Payload, Reply};
use orq_root_4::boxes::service::errors::BoxError;
use rt::{Error, Result};
use serde_json::{Map, Value, json};
use std::rc::Rc;

/// Answer an error: a [`BoxError`] verbatim, an account/git error (`status`) as `ACCOUNT_ERROR`, anything else 500.
pub fn send_box_error(reply: &Reply, error: &Error) -> Result<Payload> {
    if let Some(refusal) = error.downcast_ref::<BoxError>() {
        let mut body = Map::from_iter([("code".into(), Value::from(refusal.code.as_str())), ("message".into(), Value::from(refusal.message.clone()))]);
        if let Some(commands) = &refusal.commands {
            body.insert("commands".into(), commands.clone().into());
        }
        return reply.code(refusal.status).send(Value::Object(body));
    }
    if let Some(status) = error.prop("status").and_then(Value::as_f64).filter(|status| (400.0..600.0).contains(status)) {
        return reply.code(status as i64).send(json!({ "code": "ACCOUNT_ERROR", "message": error.message() }));
    }
    reply.code(500).send(json!({ "code": "BOXES_ERROR", "message": error.message() }))
}

/// Every route of the plugin over `service`.
pub fn register_box_routes(app: &Fastify, service: Rc<BoxService>) {
    todo!()
}
