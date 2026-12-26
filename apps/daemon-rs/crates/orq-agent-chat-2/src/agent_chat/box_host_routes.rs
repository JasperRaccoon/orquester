//! Port of apps/daemon/src/agent-chat/box-host-routes.ts
//!
//! Ephemeral AI VMs: the daemon's socket-only route the agent host calls around a box CLI's life
//! (`daemon_routes_for_host::BOX_SYNC`, spec 2026-10-19 §8.3, §8.5): the config sync before every CLI start, the transcript push
//! before a resume, the transcript mirror and the config-change set after every turn, and the mark of every turn's start. The
//! implementations are the sync track's (`BoxConfigSync`, `BoxTranscriptSync`); this only carries the agent host's calls.
//!
//! Registered ONLY on the unix-socket app, never on remote HTTP, and it requires the agent host's own bearer besides. Every path
//! in a body is a HOST path. A failure answers `{code, message}`.
use fastify::Fastify;
use orq_agent_host_support_1::agent_host::host_protocol::BoxSyncRequest;
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxTranscriptSync};
use rt::console::Logger;
use serde_json::Value;
use std::rc::Rc;

/// What [`register_box_host_routes`] needs.
#[derive(Clone)]
pub struct BoxHostRoutesDeps {
    /// The request's `authorization` header: true only for the agent host's own bearer.
    pub authorize_host: Rc<dyn Fn(Option<&str>) -> bool>,
    pub sync: Rc<dyn BoxConfigSync>,
    pub transcripts: Rc<dyn BoxTranscriptSync>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The body, field-wise; `None` for anything that is not one.
pub fn parse_box_sync_request(body: &Value) -> Option<BoxSyncRequest> {
    todo!()
}

/// `POST daemon_routes_for_host::BOX_SYNC` on the unix-socket app.
pub fn register_box_host_routes(app: &Fastify, deps: BoxHostRoutesDeps) {
    todo!()
}
