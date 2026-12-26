//! Port of apps/daemon/src/tailnet/routes.ts: `tailnet_routes` (the API's `tailnet.rs`), on both transports behind the bearer hook. The
//! daemon's HTTPS address and the operator grant are the owner's (any other principal: 403); an agent principal lists, shares and stops
//! only its own chat's previews, and its chat and project come from the principal, never the body. Classified failures answer 409
//! `TAILNET_PROBLEM` with the problem and its fix.
use super::service::TailnetService;
use fastify::Fastify;
use std::rc::Rc;

/// What [`register_tailnet_routes`] needs.
#[derive(Clone)]
pub struct TailnetRoutesDeps {
    pub service: Rc<dyn TailnetService>,
}

/// Registers the routes. The caller is `request.get::<CallerPrincipal>("principal")`, the user when absent.
pub fn register_tailnet_routes(app: &Fastify, deps: TailnetRoutesDeps) {
    todo!()
}
