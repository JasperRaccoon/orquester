//! Port of apps/daemon/src/self-update/routes.ts
use super::service::{SelfUpdateRequestResult, SelfUpdateService};
use fastify::{Fastify, Payload};
use orq_api_5::api_pkg::{SelfUpdateErrorCode, SelfUpdateRefusal, SelfUpdateStartResponse, self_update_routes};
use std::rc::Rc;

/// What [`register_self_update_routes`] uses.
#[derive(Clone)]
pub struct SelfUpdateRoutesDeps {
    pub service: Rc<SelfUpdateService>,
}

/// `/api/self-update` (spec 2026-11-13). Both transports, behind the same bearer hook as every `/api` route. GET reports the update check and the host
/// updater's last run; POST `check` runs the check now and answers the status after it; POST asks the host updater to run: 202
/// `{ started, requestedAt }`, or 409 `SelfUpdateRefusal` when a run is going or pending (with when it began, to follow it) or this install has no
/// updater.
pub fn register_self_update_routes(app: &Fastify, deps: SelfUpdateRoutesDeps) {
    let service = deps.service.clone();
    app.get(self_update_routes::STATUS, move |_, _| {
        let service = service.clone();
        async move { Ok(Payload::json(&service.status().await)) }
    });

    let service = deps.service.clone();
    app.post(self_update_routes::CHECK, move |_, _| {
        let service = service.clone();
        async move {
            service.check().await;
            Ok(Payload::json(&service.status().await))
        }
    });

    app.post(self_update_routes::STATUS, move |_, reply| {
        let service = deps.service.clone();
        async move {
            let refusal = |code, message: &str, requested_at| Payload::json(&SelfUpdateRefusal { code, message: message.into(), requested_at });
            match service.request_update().await? {
                SelfUpdateRequestResult::Unavailable => reply.code(409).send(refusal(
                    SelfUpdateErrorCode::SelfUpdateUnavailable,
                    "This install cannot update itself; update it with ./deploy.sh deploy.",
                    None,
                )),
                SelfUpdateRequestResult::Busy { requested_at } => {
                    reply.code(409).send(refusal(SelfUpdateErrorCode::SelfUpdateBusy, "An update is already running.", Some(requested_at)))
                }
                SelfUpdateRequestResult::Started { requested_at } => {
                    reply.code(202).send(Payload::json(&SelfUpdateStartResponse { started: true, requested_at }))
                }
            }
        }
    });
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
