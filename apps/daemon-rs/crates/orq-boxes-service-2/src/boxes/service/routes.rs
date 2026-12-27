//! Port of apps/daemon/src/boxes/service/routes.ts
//!
//! The plugin's HTTP routes (`box_routes`): boxes, setup logs, kinds, providers and their offers, Windows images, the connection route and the Blacksmith
//! setup. Registered on both transports like the other plugin routes; the bearer hook gates the remote one. While the plugin is off everything but reads
//! and destroying a box answers 409 `BOXES_DISABLED`. Refusals are `{ code, message }` and never carry a secret. (The box-authenticated
//! `agent_binary`/`connect` routes are the hub's; the config-changes routes are the sync module's.)
use super::BoxService;
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxErrorCode, BoxKindsResponse, BoxPurpose, BoxResponse, BoxSummary, box_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_boxes_service_1::boxes::service::settings::MachineAllowed;
use orq_config_3::config_pkg::MachineCapability;
use orq_root_4::boxes::service::errors::BoxError;
use rt::{Error, Result};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::future::Future;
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

fn answer<T: Serialize>(reply: &Reply, result: Result<T>) -> Result<Payload> {
    match result {
        Ok(value) => Ok(Payload::json(&value)),
        Err(error) => send_box_error(reply, &error),
    }
}

fn disabled() -> Error {
    BoxError::new(409, BoxErrorCode::BoxesDisabled, "Ephemeral AI VMs is turned off in Settings → Plugins.").into()
}

/// A route that changes something or spends money: refused while the plugin is off (`run` is then never polled).
async fn guarded<T: Serialize>(service: &BoxService, reply: &Reply, run: impl Future<Output = Result<T>>) -> Result<Payload> {
    if !service.enabled() {
        return send_box_error(reply, &disabled());
    }
    answer(reply, run.await)
}

/// A guarded route whose work continues in the background: 202 with no body.
async fn accepted(service: &BoxService, reply: &Reply, run: impl Future<Output = Result<()>>) -> Result<Payload> {
    if !service.enabled() {
        return send_box_error(reply, &disabled());
    }
    match run.await {
        Ok(()) => reply.code(202).send(Payload::Undefined),
        Err(error) => send_box_error(reply, &error),
    }
}

fn box_summary(service: &BoxService, id: &str) -> Result<BoxSummary> {
    service.registry.summary(id).ok_or_else(|| BoxError::new(404, BoxErrorCode::BoxNotFound, "No such box.").into())
}

/// Machines (tailnet machines spec §4.1): an agent's request (any principal but the owner's) is offered only the owner's machines it may run commands on; a
/// Hidden one is as unknown as a machine never paired. `None`: the owner, who sees every machine.
fn machine_filter(service: &Rc<BoxService>, request: &Request) -> Option<MachineAllowed> {
    if matches!(request.get::<CallerPrincipal>("principal"), None | Some(CallerPrincipal::User)) {
        return None;
    }
    let service = service.clone();
    Some(Rc::new(move |box_id| service.machine_access().is_none_or(|access| access.allows_box(box_id, MachineCapability::Commands))))
}

/// Registers `$app.$method($path)` with the service, the request and the reply in scope of `$body`.
macro_rules! route {
    ($app:ident, $source:ident, $method:ident, $path:expr, |$service:ident, $request:ident, $reply:ident| $body:expr) => {{
        let source = $source.clone();
        $app.$method($path, move |$request, $reply| {
            let $service = source.clone();
            async move { $body }
        });
    }};
}

/// Every route of the plugin over `service`.
pub fn register_box_routes(app: &Fastify, service: Rc<BoxService>) {
    route!(app, service, get, box_routes::LIST, |service, _request, _reply| Ok(Payload::json(&service.boxes_response())));

    route!(app, service, get, box_routes::KINDS, |service, request, reply| {
        let kinds = async { Ok(BoxKindsResponse { kinds: service.settings.kinds(machine_filter(&service, &request)).await }) };
        guarded(&service, &reply, kinds).await
    });

    route!(app, service, get, box_routes::PROVIDERS, |service, _request, _reply| Ok(Payload::json(&service.settings.providers_response())));

    route!(app, service, get, box_routes::CONNECTION, |service, _request, _reply| {
        Ok(Payload::json(&service.settings.load_connection_settings(Default::default()).await))
    });
    route!(app, service, put, box_routes::CONNECTION, |service, request, reply| {
        let body = request.body_value().unwrap_or_default();
        guarded(&service, &reply, service.settings.set_connection(&body)).await
    });
    route!(app, service, post, box_routes::CONNECTION_TEST, |service, _request, reply| {
        guarded(&service, &reply, service.settings.test_connection()).await
    });
    route!(app, service, post, box_routes::CONNECTION_TAILSCALE_SERVE, |service, _request, reply| {
        guarded(&service, &reply, async { service.settings.setup_tailscale_serve().await }).await
    });

    route!(app, service, get, box_routes::BLACKSMITH, |service, _request, _reply| Ok(Payload::json(&service.settings.blacksmith_response())));
    route!(app, service, put, box_routes::BLACKSMITH, |service, request, reply| {
        let body = request.body_value().unwrap_or_default();
        guarded(&service, &reply, service.settings.set_blacksmith(&body)).await
    });
    route!(app, service, post, box_routes::BLACKSMITH_TEST, |service, _request, reply| {
        accepted(&service, &reply, service.start_blacksmith_test()).await
    });

    // Bring-your-own machines (service::byo). Removing one stays possible while the plugin is off.
    route!(app, service, post, box_routes::BYO_MACHINES, |service, request, reply| {
        let body = request.body_value().unwrap_or_default();
        guarded(&service, &reply, service.byo.add(&body)).await
    });
    route!(app, service, patch, "/api/boxes/byo/:id", |service, request, reply| {
        let body = request.body_value().unwrap_or_default();
        let update = async { Ok(BoxResponse { r#box: service.byo.update(request.param("id"), &body).await? }) };
        guarded(&service, &reply, update).await
    });
    route!(app, service, delete, "/api/boxes/byo/:id", |service, request, reply| answer(&reply, service.byo.remove(request.param("id")).await));
    route!(app, service, post, "/api/boxes/byo/:id/pairing", |service, request, reply| {
        guarded(&service, &reply, service.byo.new_pairing(request.param("id"))).await
    });

    route!(app, service, get, "/api/boxes/:id", |service, request, reply| {
        answer(&reply, box_summary(&service, request.param("id")).map(|summary| BoxResponse { r#box: summary }))
    });
    route!(app, service, get, "/api/boxes/:id/setup-log", |service, request, reply| {
        let id = request.param("id");
        let text = match box_summary(&service, id) {
            Ok(_) => service.setup_log(id).await,
            Err(error) => Err(error),
        };
        match text {
            Ok(text) => reply.header("Content-Type", "text/plain; charset=utf-8").send(text),
            Err(error) => send_box_error(&reply, &error),
        }
    });
    // Not guarded: a box that exists must stay destroyable while the plugin is off (it still bills).
    route!(app, service, delete, "/api/boxes/:id", |service, request, reply| {
        let destroy = async {
            let summary = box_summary(&service, request.param("id"))?;
            if summary.purpose == BoxPurpose::Project {
                let message = "This box belongs to a project: delete the project to destroy it.";
                return Err(BoxError::new(409, BoxErrorCode::BoxIsProject, message).into());
            }
            // One of the owner's machines lent to a chat is released (given back), not destroyed.
            Ok(BoxResponse { r#box: service.destroy_box(&summary.id, BoxDestroyedReason::Deleted, None).await? })
        };
        answer(&reply, destroy.await)
    });

    route!(app, service, put, "/api/boxes/providers/:id", |service, request, reply| {
        let body = request.body_value().unwrap_or_default();
        guarded(&service, &reply, service.settings.set_credentials(request.param("id"), &body)).await
    });
    route!(app, service, delete, "/api/boxes/providers/:id", |service, request, reply| {
        guarded(&service, &reply, service.settings.delete_credentials(request.param("id"))).await
    });
    route!(app, service, get, "/api/boxes/providers/:id/offers", |service, request, reply| {
        let kind = request.query_str("kind");
        guarded(&service, &reply, service.settings.offers(request.param("id"), kind.as_deref(), machine_filter(&service, &request))).await
    });
    route!(app, service, post, "/api/boxes/providers/:id/windows-image", |service, request, reply| {
        accepted(&service, &reply, service.settings.prepare_windows_image(request.param("id"))).await
    });
}
