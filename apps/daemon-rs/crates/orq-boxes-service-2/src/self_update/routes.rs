//! Port of apps/daemon/src/self-update/routes.ts
use super::service::SelfUpdateService;
use fastify::Fastify;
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
    todo!()
}
