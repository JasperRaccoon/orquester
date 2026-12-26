//! Port of apps/daemon/src/boxes/remote/exec/stats.ts
//!
//! `GET /api/boxes/:id/stats` (`boxRoutes.stats`): a connected box's CPU, memory, disk and uptime (`sys.stats` from `orq-agent`), for
//! the plugin page. A user-authenticated route like the plugin's others; it reveals nothing secret. 404 for an unknown box, 409
//! `BOX_NOT_READY` while it is away or destroyed, 502 `BOX_ERROR` when the box does not answer.
use fastify::{Fastify, Payload};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry, BoxRequestOptions};
use serde_json::json;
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
    app.get(BOX_STATS_ROUTE, move |request, reply| {
        let deps = deps.clone();
        async move {
            let Some(record) = deps.registry.get(request.param("id")) else {
                return reply.code(404).send(json!({ "code": "BOX_NOT_FOUND", "message": "There is no such box." }));
            };
            let connection = deps.hub.get(&record.id).filter(|connection| record.state != "destroyed" && connection.connected());
            let Some(connection) = connection else {
                return reply.code(409).send(json!({ "code": "BOX_NOT_READY", "message": "The box is not connected right now." }));
            };
            // The box's answer as it is: a newer `orq-agent` may report more.
            match connection.request_value("sys.stats", json!({}), BoxRequestOptions { timeout_ms: Some(10_000), ..Default::default() }).await {
                Ok(stats) => Ok(Payload::json(&stats)),
                Err(error) => {
                    let message = format!("The box did not report its stats: {}", error.message());
                    reply.code(502).send(json!({ "code": "BOX_ERROR", "message": message }))
                }
            }
        }
    });
}

#[cfg(test)]
#[path = "stats_test.rs"]
mod stats_test;
