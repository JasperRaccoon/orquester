//! Port of apps/daemon/src/boxes/remote/exec/stats.ts
//!
//! `GET /api/boxes/:id/stats` (`boxRoutes.stats`): a connected box's CPU, memory, disk and uptime (`sys.stats` from `orq-agent`), for
//! the plugin page. A user-authenticated route like the plugin's others; it reveals nothing secret. 404 for an unknown box, 409
//! `BOX_NOT_READY` while it is away or destroyed, 502 `BOX_ERROR` when the box does not answer.
use fastify::Fastify;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use std::rc::Rc;

/// What [`register_box_stats_route`] reads.
#[derive(Clone)]
pub struct BoxStatsRouteDeps {
    /// `get` is used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` is used.
    pub hub: Rc<dyn BoxHub>,
}

/// The route's path pattern; `boxRoutes.stats(id)` builds the same path for clients.
pub const BOX_STATS_ROUTE: &str = "/api/boxes/:id/stats";

/// Register [`BOX_STATS_ROUTE`].
pub fn register_box_stats_route(app: &Fastify, deps: BoxStatsRouteDeps) {
    todo!()
}
