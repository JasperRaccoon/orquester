//! Port of apps/daemon/src/boxes/sync/routes.ts
//!
//! Box → host config changes over HTTP (paths from `box_routes`), on both transports:
//!
//! - `GET box_routes::CONFIG_CHANGES` → `BoxConfigChangesResponse` (pending first, no diffs).
//! - `GET box_routes::config_change(id)` → `BoxConfigChangeResponse`, with every file and diff.
//! - `POST box_routes::config_change(id)` `DecideBoxConfigChangeRequest` → `BoxConfigChangeResponse`. Only a person decides: a request carrying an agent or
//!   external principal is refused 403 `PERMISSION_DENIED` (as tool approvals are), so no agent can approve its own box's change.
//!
//! Every refusal is `{ code, message }`; a message never quotes file content.
use super::config_sync::{BoxConfigSyncService, BoxSyncError, BoxSyncLogger};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, RouteOptions};
use orq_agent_chat_2::agent_chat::route_support::pattern;
use orq_agent_chat_2::agent_chat::tool_approvals::request_principal;
use orq_api_5::api_pkg::{
    BOX_CONFIG_CHANGES_EVENT, BOXES_CHANNEL, BoxConfigChangeDecision, BoxConfigChangeResponse, BoxConfigChangeSet, BoxConfigChangesResponse,
    CallerPrincipal, box_routes,
};
use orq_root_3::broadcaster::EventPublisher;
use rt::Result;
use serde_json::{Value, json};
use std::rc::Rc;

/// TS `Pick<BoxConfigSyncService, "listChanges" | "getChange" | "decide">`.
#[async_trait(?Send)]
pub trait BoxConfigChanges {
    /// See [`BoxConfigSyncService::list_changes`].
    async fn list_changes(&self) -> Result<Vec<BoxConfigChangeSet>>;
    /// See [`BoxConfigSyncService::get_change`].
    async fn get_change(&self, id: &str) -> Result<BoxConfigChangeSet>;
    /// See [`BoxConfigSyncService::decide`].
    async fn decide(&self, id: &str, decision: BoxConfigChangeDecision) -> Result<BoxConfigChangeSet>;
}
#[async_trait(?Send)]
impl BoxConfigChanges for BoxConfigSyncService {
    async fn list_changes(&self) -> Result<Vec<BoxConfigChangeSet>> {
        BoxConfigSyncService::list_changes(self).await
    }
    async fn get_change(&self, id: &str) -> Result<BoxConfigChangeSet> {
        BoxConfigSyncService::get_change(self, id).await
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

fn parse_decision(body: Option<&Value>) -> Option<BoxConfigChangeDecision> {
    match body?.get("decision")?.as_str()? {
        "approve" => Some(BoxConfigChangeDecision::Approve),
        "deny" => Some(BoxConfigChangeDecision::Deny),
        _ => None,
    }
}

fn refuse(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    reply.code(status).send_json(&json!({ "code": code, "message": message }))
}

/// The three routes.
pub fn register_box_config_change_routes(app: &Fastify, deps: BoxConfigChangeRoutesDeps) {
    let logger = deps.logger.unwrap_or_else(rt::console::console);
    let sync = deps.sync.clone();
    app.get(box_routes::CONFIG_CHANGES, move |_request, _reply| {
        let sync = sync.clone();
        async move { Ok(Payload::json(&BoxConfigChangesResponse { changes: sync.list_changes().await? })) }
    });
    let sync = deps.sync.clone();
    app.get(&pattern(&box_routes::config_change(":id")), move |request, reply| {
        let sync = sync.clone();
        async move {
            match sync.get_change(request.param("id")).await {
                Ok(change) => Ok(Payload::json(&BoxConfigChangeResponse { change })),
                Err(error) => match error.downcast_ref::<BoxSyncError>() {
                    Some(error) => refuse(&reply, error.status, &error.code, &error.message),
                    None => Err(error),
                },
            }
        }
    });
    let options = RouteOptions::body_limit(DECIDE_BODY_LIMIT);
    app.post_with(&pattern(&box_routes::config_change(":id")), options, move |request, reply| {
        let (sync, logger) = (deps.sync.clone(), logger.clone());
        async move {
            if !matches!(request_principal(&request), CallerPrincipal::User) {
                return refuse(&reply, 403, "PERMISSION_DENIED", "Only a person approves or denies box config changes.");
            }
            let Some(decision) = parse_decision(request.body_value().as_ref()) else {
                return refuse(&reply, 400, "BOX_INVALID_REQUEST", "`decision` must be \"approve\" or \"deny\".");
            };
            match sync.decide(request.param("id"), decision).await {
                Ok(change) => Ok(Payload::json(&BoxConfigChangeResponse { change })),
                Err(error) => {
                    if let Some(error) = error.downcast_ref::<BoxSyncError>() {
                        return refuse(&reply, error.status, &error.code, &error.message);
                    }
                    logger.error(&format!("boxes: deciding a config change failed ({})", error.name()));
                    refuse(&reply, 500, "BOX_SYNC_FAILED", "Deciding the change failed.")
                }
            }
        }
    });
}

/// The `publish` option of [`BoxConfigSyncService`], on the daemon's broadcaster.
pub fn box_config_changes_publisher(broadcaster: Rc<dyn EventPublisher>) -> Rc<dyn Fn(&BoxConfigChangesResponse)> {
    Rc::new(move |payload| broadcaster.publish(BOXES_CHANNEL, BOX_CONFIG_CHANGES_EVENT, rt::json::to_value(payload)))
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
