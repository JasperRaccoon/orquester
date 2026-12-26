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
use crate::boxes::service::byo::{ByoMachines, PairingScriptOutcome};
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::box_routes;
use orq_boxes_service_1::boxes::hub::hub::BoxHubServer;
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
    todo!()
}
