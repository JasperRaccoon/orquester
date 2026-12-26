//! Port of apps/daemon/src/boxes/sync/routes.ts
//!
//! Box → host config changes over HTTP (spec §8.3; paths from `box_routes`), on both transports:
//!
//! - `GET box_routes::CONFIG_CHANGES` → `BoxConfigChangesResponse` (pending first).
//! - `POST box_routes::config_change(id)` `DecideBoxConfigChangeRequest` → `{ change }`. Only a person decides: a request carrying an agent or
//!   external principal is refused 403 `PERMISSION_DENIED` (as tool approvals are), so no agent can approve its own box's change.
//!
//! Every refusal is `{ code, message }`; a message never quotes file content.
use super::config_sync::{BoxConfigSyncService, BoxSyncError, BoxSyncLogger};
use async_trait::async_trait;
use fastify::Fastify;
use orq_agent_chat_2::agent_chat::tool_approvals::request_principal;
use orq_api_5::api_pkg::{BOX_CONFIG_CHANGES_EVENT, BOXES_CHANNEL, BoxConfigChangeDecision, BoxConfigChangeSet, BoxConfigChangesResponse, box_routes};
use orq_root_3::broadcaster::EventPublisher;
use rt::Result;
use std::rc::Rc;

/// TS `Pick<BoxConfigSyncService, "listChanges" | "decide">`.
#[async_trait(?Send)]
pub trait BoxConfigChanges {
    /// See [`BoxConfigSyncService::list_changes`].
    async fn list_changes(&self) -> Result<Vec<BoxConfigChangeSet>>;
    /// See [`BoxConfigSyncService::decide`].
    async fn decide(&self, id: &str, decision: BoxConfigChangeDecision) -> Result<BoxConfigChangeSet>;
}
#[async_trait(?Send)]
impl BoxConfigChanges for BoxConfigSyncService {
    async fn list_changes(&self) -> Result<Vec<BoxConfigChangeSet>> {
        BoxConfigSyncService::list_changes(self).await
    }
    async fn decide(&self, id: &str, decision: BoxConfigChangeDecision) -> Result<BoxConfigChangeSet> {
        BoxConfigSyncService::decide(self, id, decision).await
    }
}

/// What [`register_box_config_change_routes`] needs.
#[derive(Clone)]
pub struct BoxConfigChangeRoutesDeps {
    pub sync: Rc<dyn BoxConfigChanges>,
    /// Only `error` is used. Default: the console.
    pub logger: Option<Rc<dyn BoxSyncLogger>>,
}

const DECIDE_BODY_LIMIT: i64 = 4 * 1024;

/// The two routes.
pub fn register_box_config_change_routes(app: &Fastify, deps: BoxConfigChangeRoutesDeps) {
    todo!()
}

/// The `publish` option of [`BoxConfigSyncService`], on the daemon's broadcaster.
pub fn box_config_changes_publisher(broadcaster: Rc<dyn EventPublisher>) -> Rc<dyn Fn(&BoxConfigChangesResponse)> {
    Rc::new(move |payload| broadcaster.publish(BOXES_CHANNEL, BOX_CONFIG_CHANGES_EVENT, rt::json::to_value(payload)))
}
