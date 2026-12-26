//! Port of apps/daemon/src/boxes/hub/routes.ts
//!
//! The hub's REMOTE routes. Boxes have no daemon login, so these are exempt from the user-auth hook (exactly these route patterns:
//! [`BOX_HUB_PUBLIC_ROUTES`]) and accept nothing but box authentication:
//!
//! - `box_routes::CONNECT`: the box's WebSocket; authenticated by its `hello`.
//! - `box_routes::agent_binary(platform)`: `orq-agent` downloads; `Authorization: Bearer <bootstrap token | box credential>` or
//!   `Authorization: GitHubOIDC <jwt>` + `X-Orq-Box-Id`.
//! - `box_routes::bootstrap_script(variant)`: the second stage of a staged bootstrap (`bootstrap`), authenticated exactly like the downloads. Generic per
//!   variant and secret-free; box auth keeps the route from being an open endpoint.
//! - `box_routes::pair(code)`: a bring-your-own machine's pairing script (sh, or PowerShell for Windows). Its one-time code is its only authentication
//!   (`service::byo` spends it on the first fetch, expires it, and throttles failures per client); the answer carries that machine's single-use bootstrap
//!   token and nothing else. Every refusal is the same 404 (or 429), so it says nothing about which codes exist; the code is never logged.
//!
//! Requires the websocket plugin registered at the root (the daemon's index does).
use crate::boxes::service::byo::{ByoMachines, PairingRefusal, PairingScriptOutcome};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply};
use orq_api_5::api_pkg::{BOX_AGENT_PLATFORMS, box_routes};
use orq_boxes_service_1::boxes::hub::hub::BoxHubServer;
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::bootstrap_second_stage;
use rt::Result;
use rt::fs::{ReadStreamOptions, create_read_stream};
use serde_json::json;
use std::rc::Rc;

const AGENT_BINARY_ROUTE: &str = "/api/boxes/agent/:platform";
const BOOTSTRAP_SCRIPT_ROUTE: &str = "/api/boxes/bootstrap/:variant";
pub const BYO_PAIR_ROUTE: &str = "/api/boxes/pair/:code";

/// Route patterns the daemon's user-auth hook must let through (they do box auth themselves).
pub const BOX_HUB_PUBLIC_ROUTES: &[&str] = &[box_routes::CONNECT, AGENT_BINARY_ROUTE, BOOTSTRAP_SCRIPT_ROUTE, BYO_PAIR_ROUTE];

/// The pair route's source of scripts ([`ByoMachines`]).
#[async_trait(?Send)]
pub trait BoxPairingScripts {
    /// `client`: the request's address.
    async fn pairing_script(&self, code: &str, client: &str) -> PairingScriptOutcome;
}
#[async_trait(?Send)]
impl BoxPairingScripts for ByoMachines {
    async fn pairing_script(&self, code: &str, client: &str) -> PairingScriptOutcome {
        ByoMachines::pairing_script(self, code, client).await
    }
}

/// Options of [`register_box_hub_routes`].
#[derive(Clone, Default)]
pub struct BoxHubRoutesOptions {
    /// `None`: the pair route answers 404.
    pub pairing: Option<Rc<dyn BoxPairingScripts>>,
}

/// Registers them in a scope of their own.
pub fn register_box_hub_routes(app: &Fastify, hub: Rc<dyn BoxHubServer>, options: BoxHubRoutesOptions) {
    app.register(move |instance| async move {
        let connect_hub = hub.clone();
        instance.get_ws(box_routes::CONNECT, move |socket, _| {
            connect_hub.accept_web_socket(socket);
            async { Ok(()) }
        });

        let binary_hub = hub.clone();
        instance.get(AGENT_BINARY_ROUTE, move |request, reply| {
            let hub = binary_hub.clone();
            async move {
                let Some(box_id) = hub.authorize_download(&request.headers()).await else { return unauthorized(&reply) };
                let platform = request.param("platform");
                if !BOX_AGENT_PLATFORMS.contains(&platform) {
                    return reply.code(404).send(json!({ "code": "UNKNOWN_PLATFORM", "message": format!("No orq-agent platform {platform}") }));
                }
                let build = match hub.builds() {
                    Some(builds) => builds.resolve(platform).await?,
                    None => None,
                };
                let Some(build) = build else {
                    return reply.code(404).send(json!({ "code": "NO_BUILD", "message": format!("No orq-agent build for {platform}") }));
                };
                request.log().info_with(json!({ "boxId": box_id, "platform": platform }), "serving orq-agent");
                reply
                    .header("content-type", "application/octet-stream")
                    .header("content-length", build.size)
                    .header("cache-control", "no-store")
                    .header("x-orq-agent-sha256", build.sha256)
                    .header("x-orq-agent-version", build.version)
                    .send(create_read_stream(&build.path, ReadStreamOptions::default()))
            }
        });

        instance.get(BOOTSTRAP_SCRIPT_ROUTE, move |request, reply| {
            let hub = hub.clone();
            async move {
                let Some(box_id) = hub.authorize_download(&request.headers()).await else { return unauthorized(&reply) };
                let variant = request.param("variant");
                let Some(script) = bootstrap_second_stage(variant) else {
                    return reply.code(404).send(json!({ "code": "UNKNOWN_VARIANT", "message": format!("No bootstrap variant {variant}") }));
                };
                request.log().info_with(json!({ "boxId": box_id, "variant": variant }), "serving the bootstrap's second stage");
                reply.header("content-type", "text/x-shellscript").header("cache-control", "no-store").send(script)
            }
        });

        instance.get(BYO_PAIR_ROUTE, move |request, reply| {
            let pairing = options.pairing.clone();
            async move {
                let outcome = match pairing {
                    Some(pairing) => pairing.pairing_script(request.param("code"), &request.ip().unwrap_or_default()).await,
                    None => PairingScriptOutcome::Refused(PairingRefusal {
                        status: 404,
                        code: "PAIRING_NOT_FOUND".into(),
                        message: "Pairing is not available.".into(),
                        retry_after_seconds: None,
                    }),
                };
                reply.header("cache-control", "no-store");
                match outcome {
                    PairingScriptOutcome::Refused(refusal) => {
                        if let Some(seconds) = refusal.retry_after_seconds {
                            reply.header("retry-after", seconds);
                        }
                        reply.code(refusal.status.into()).send(json!({ "code": refusal.code, "message": refusal.message }))
                    }
                    PairingScriptOutcome::Script { script, content_type } => {
                        request.log().info("serving a pairing script");
                        reply.header("content-type", content_type).send(script)
                    }
                }
            }
        });
        Ok(())
    });
}

fn unauthorized(reply: &Reply) -> Result<Payload> {
    reply.code(401).send(json!({ "code": "UNAUTHORIZED", "message": "Box authentication is required for this route." }))
}

#[cfg(test)]
#[path = "pair_route_test.rs"]
mod pair_route_test;
